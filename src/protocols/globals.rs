//! Taking a global away from clients without disconnecting the ones that are just now asking
//! for it.
//!
//! A client learns about a global, such as a screen, from an event, and attaches to it with a
//! request of its own some time later. A global that's removed in between is gone by the time
//! the request arrives, and attaching to a global that doesn't exist is a protocol error, which
//! disconnects the client. A screen that comes and goes within a few milliseconds, as happens
//! while a dock's screens settle, took every app in the session down that way.
//!
//! So a global is retired in two steps. Clients are told straight away that it's gone, and it
//! stops being offered to new ones, but it stays there to attach to for a while longer.

use std::time::Duration;

use smithay::reexports::{
    calloop::{
        timer::{TimeoutAction, Timer},
        LoopHandle,
    },
    wayland_server::{backend::GlobalId, DisplayHandle},
};

/// Lets clients attach to each of these globals, for ones with nothing to set up or send when
/// a client does.
macro_rules! plain_global {
    ($($interface:ty),+ $(,)?) => {
        $(
            impl smithay::reexports::wayland_server::GlobalDispatch<$interface, ()>
                for $crate::state::State
            {
                fn bind(
                    _state: &mut Self,
                    _handle: &smithay::reexports::wayland_server::DisplayHandle,
                    _client: &smithay::reexports::wayland_server::Client,
                    resource: smithay::reexports::wayland_server::New<$interface>,
                    _global_data: &(),
                    data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
                ) {
                    data_init.init(resource, ());
                }
            }
        )+
    };
}
pub(crate) use plain_global;

/// How long a retired global can still be attached to. Clients only need long enough to read
/// the event saying it's gone, and this leaves plenty for one that's busy or swapped out.
pub const LINGER: Duration = Duration::from_secs(10);

/// Tells clients that `global` is gone, and removes it for good once `linger` has passed.
pub fn retire<D: 'static>(
    display: &DisplayHandle,
    handle: &LoopHandle<'static, D>,
    global: GlobalId,
    linger: Duration,
) {
    display.disable_global::<D>(global.clone());

    let display = display.clone();
    let removal = handle.insert_source(Timer::from_duration(linger), move |_, _, _| {
        display.remove_global::<D>(global.clone());
        TimeoutAction::Drop
    });
    if let Err(error) = removal {
        // It stays disabled, which costs nothing but its place in the list of globals.
        tracing::warn!(%error, "couldn't set up the removal of a retired global");
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::net::UnixStream,
        sync::{mpsc, Arc},
        thread,
    };

    use smithay::reexports::{
        calloop::EventLoop,
        wayland_server::{
            backend::ClientData, protocol::wl_output::WlOutput, Client, DataInit, Dispatch,
            Display, GlobalDispatch, New,
        },
    };
    use wayland_client::{
        protocol::{wl_output, wl_registry},
        Connection, QueueHandle,
    };

    use super::*;

    /// The compositor's side: a screen that says its name to whoever attaches to it.
    struct Server;

    impl GlobalDispatch<WlOutput, ()> for Server {
        fn bind(
            _state: &mut Self,
            _display: &DisplayHandle,
            _client: &Client,
            resource: New<WlOutput>,
            _data: &(),
            data_init: &mut DataInit<'_, Self>,
        ) {
            data_init.init(resource, ()).name("probe".into());
        }
    }

    impl Dispatch<WlOutput, ()> for Server {
        fn request(
            _state: &mut Self,
            _client: &Client,
            _output: &WlOutput,
            _request: <WlOutput as smithay::reexports::wayland_server::Resource>::Request,
            _data: &(),
            _display: &DisplayHandle,
            _data_init: &mut DataInit<'_, Self>,
        ) {
        }
    }

    struct NoData;

    impl ClientData for NoData {}

    /// An app that attaches to every screen it hears of, as toolkits do.
    #[derive(Default)]
    struct App {
        attached_to: Option<String>,
    }

    impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for App {
        fn event(
            _state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _data: &(),
            _connection: &Connection,
            queue: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                if interface == "wl_output" {
                    registry.bind::<wl_output::WlOutput, _, _>(name, version, queue, ());
                }
            }
        }
    }

    impl wayland_client::Dispatch<wl_output::WlOutput, ()> for App {
        fn event(
            state: &mut Self,
            _output: &wl_output::WlOutput,
            event: wl_output::Event,
            _data: &(),
            _connection: &Connection,
            _queue: &QueueHandle<Self>,
        ) {
            if let wl_output::Event::Name { name } = event {
                state.attached_to = Some(name);
            }
        }
    }

    /// Brings a screen up and takes it away again with `take_away` before the app has had a
    /// chance to react to it, which is what a screen that flickers on while docking does. Gives
    /// the name of the screen the app ended up attached to, or `Err` if it was disconnected.
    fn flicker_a_screen(
        take_away: impl FnOnce(&DisplayHandle, &LoopHandle<'static, Server>, GlobalId),
    ) -> (Result<Option<String>, String>, GlobalId, Probe) {
        let event_loop = EventLoop::<Server>::try_new().unwrap();
        let mut display = Display::<Server>::new().unwrap();
        let mut handle = display.handle();
        let (server_end, app_end) = UnixStream::pair().unwrap();
        handle.insert_client(server_end, Arc::new(NoData)).unwrap();

        let (listening, is_listening) = mpsc::channel();
        let (flickered, has_flickered) = mpsc::channel();
        let app = thread::spawn(move || -> Result<Option<String>, String> {
            let connection = Connection::from_socket(app_end).unwrap();
            let mut queue = connection.new_event_queue();
            let mut app = App::default();
            connection.display().get_registry(&queue.handle(), ());
            let mut roundtrip = || queue.roundtrip(&mut app).map_err(|error| error.to_string());

            roundtrip()?;
            listening.send(()).unwrap();
            has_flickered.recv().unwrap();
            // The first of these hears of the screen and asks to attach to it, and the second
            // hears how that went.
            roundtrip()?;
            roundtrip()?;
            Ok(app.attached_to)
        });

        let mut server = Server;
        let mut flicker = Some(take_away);
        let mut global = None;
        while !app.is_finished() {
            display.dispatch_clients(&mut server).unwrap();
            if is_listening.try_recv().is_ok() {
                let id = handle.create_global::<Server, WlOutput, ()>(4, ());
                (flicker.take().unwrap())(&handle, &event_loop.handle(), id.clone());
                global = Some(id);
                flickered.send(()).unwrap();
            }
            display.flush_clients().unwrap();
            thread::sleep(Duration::from_millis(1));
        }

        let outcome = app.join().unwrap();
        let probe = Probe {
            event_loop,
            display,
            server,
        };
        (outcome, global.unwrap(), probe)
    }

    /// What's left of the compositor's side once the app is done, to look at afterwards.
    struct Probe {
        event_loop: EventLoop<'static, Server>,
        display: Display<Server>,
        server: Server,
    }

    impl Probe {
        fn has_global(&self, global: &GlobalId) -> bool {
            self.display
                .handle()
                .backend_handle()
                .global_info(global.clone())
                .is_ok()
        }
    }

    /// The failure this module is here to avoid, to show that the test above brings it about.
    #[test]
    fn removing_a_screen_outright_disconnects_an_app_attaching_to_it() {
        let (outcome, ..) = flicker_a_screen(|display, _, global| {
            display.remove_global::<Server>(global);
        });
        assert!(outcome.is_err(), "the app got away with it: {outcome:?}");
    }

    #[test]
    fn an_app_can_still_attach_to_a_retired_screen() {
        let (outcome, global, probe) = flicker_a_screen(|display, handle, global| {
            retire(display, handle, global, Duration::from_secs(60));
        });
        assert_eq!(outcome, Ok(Some("probe".into())));
        assert!(probe.has_global(&global));
    }

    #[test]
    fn a_retired_screen_is_removed_once_it_has_lingered() {
        let linger = Duration::from_millis(20);
        let (outcome, global, mut probe) = flicker_a_screen(|display, handle, global| {
            retire(display, handle, global, linger);
        });
        assert!(outcome.is_ok());

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while probe.has_global(&global) && std::time::Instant::now() < deadline {
            probe
                .event_loop
                .dispatch(linger, &mut probe.server)
                .unwrap();
        }
        assert!(!probe.has_global(&global));
    }
}
