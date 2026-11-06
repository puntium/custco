mod backend;
mod grabs;
mod handlers;
mod handles;
mod input;
mod layers;
mod resize;
mod snap;
mod state;
mod titlebar;

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use crate::state::State;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    let display: Display<State> = Display::new()?;

    let (graphics, winit_events) = smithay::backend::winit::init()?;
    let mut state = State::new(&mut event_loop, display, graphics);
    backend::init(&mut event_loop, &mut state, winit_events)?;

    tracing::info!(socket = ?state.socket_name, "custco is running");

    event_loop.run(None, &mut state, |_| {})?;
    Ok(())
}
