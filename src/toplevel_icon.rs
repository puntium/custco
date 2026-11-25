//! Icons that windows set for themselves, through xdg-toplevel-icon. An app gives a window
//! either the name of an icon from the icon theme or the icon's pixels at a few sizes, and can
//! change it whenever it likes, which is how an app could draw an unread count onto its icon.
//!
//! A window that has set an icon shows it in the bar and the switchers, in place of the icon
//! from its app's `.desktop` file. An icon that comes with pixels is drawn from them, whether
//! or not it has a name too, since a count drawn onto an icon is only in the pixels. One with
//! just a name is looked up in the icon theme, and if it isn't there the window is back to
//! its app's icon. A window rule's `icon` goes in place of them all, for the windows it matches.
//!
//! Every icon set is logged, so the log says which apps use this and whether what they send
//! changes.
//!
//! The protocol is handled here rather than by Smithay's `xdg_toplevel_icon` module. In
//! Smithay 0.7.0 that module disconnects a client that destroys an icon and then its buffer,
//! which is allowed and is what Chrome and Electron apps do: the hook that watches the buffer
//! is never taken off, because `ShmBufferUserData::remove_destruction_hook` removes the
//! wrong one.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Mutex},
};

use smithay::{
    desktop::Window,
    reexports::wayland_server::{
        protocol::{wl_buffer::WlBuffer, wl_shm},
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    },
    wayland::{
        compositor::with_states,
        shell::xdg::XdgToplevelSurfaceData,
        shm::{with_buffer_contents, BufferData},
    },
};
use wayland_protocols::xdg::{
    shell::server::xdg_toplevel::XdgToplevel,
    toplevel_icon::v1::server::{
        xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
        xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
    },
};

use crate::{
    icons::{self, Icon},
    state::State,
    titlebar,
};

/// The icon size custco asks apps for, in logical pixels: the biggest it shows an app's icon
/// at, which is the Alt+Tab switcher's.
const WANTED_SIZE: i32 = 48;

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<State, XdgToplevelIconManagerV1, ()>(1, ());
}

/// An icon while the app is putting it together, and after: once it has been set on a window
/// it can't be changed.
#[derive(Default)]
pub struct IconData(Mutex<Draft>);

#[derive(Default)]
struct Draft {
    name: Option<String>,
    buffers: Vec<Buffer>,
    set: bool,
}

struct Buffer {
    buffer: WlBuffer,
    size: i32,
    scale: i32,
}

/// What a window has set as its icon so far, kept on its surface: how many times, and the
/// icon it has now.
#[derive(Default)]
struct History {
    times: u32,
    last: Option<OwnIcon>,
}

/// An icon a window set for itself. Two with the same name and the same pixels are equal,
/// whichever windows they're on.
#[derive(Clone)]
pub struct OwnIcon(Arc<Sent>);

/// One icon as it was set: its theme name and its buffers, smallest first.
struct Sent {
    name: Option<String>,
    buffers: Vec<Pixels>,
    /// A hash of the name and of every buffer's size, scale and pixels.
    id: u64,
}

/// A copy of one of an icon's buffers.
struct Pixels {
    size: i32,
    scale: i32,
    stride: usize,
    format: wl_shm::Format,
    bytes: Vec<u8>,
}

impl PartialEq for OwnIcon {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl OwnIcon {
    /// What the icon is kept under once it's been made ready to draw.
    pub fn key(&self) -> String {
        format!("\0own\0{:016x}", self.0.id)
    }

    /// The icon `size` pixels across: from the buffer nearest that size if it came with
    /// pixels that can be read, and from the icon theme by its name otherwise.
    pub fn at(&self, size: i32) -> Option<Icon> {
        let readable = self.0.buffers.iter().filter(|pixels| pixels.readable());
        let nearest = readable.min_by_key(|pixels| {
            if pixels.size >= size {
                (0, pixels.size - size)
            } else {
                (1, size - pixels.size)
            }
        });
        match nearest {
            Some(pixels) => Some(pixels.icon().fit(size)),
            None => icons::named(self.0.name.as_deref()?, size),
        }
    }
}

impl Pixels {
    /// Whether the buffer is in one of the two formats every client can make.
    fn readable(&self) -> bool {
        matches!(
            self.format,
            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888
        )
    }

    /// The buffer as an icon. Its colours come multiplied by their alpha, and an icon's
    /// aren't.
    fn icon(&self) -> Icon {
        let opaque = self.format == wl_shm::Format::Xrgb8888;
        let size = self.size.max(0) as usize;
        let mut pixels = Vec::with_capacity(size * size);
        for y in 0..size {
            for x in 0..size {
                let at = y * self.stride + x * 4;
                let Some(&[b, g, r, a]) = self.bytes.get(at..at + 4).and_then(|p| p.first_chunk())
                else {
                    pixels.push([0.0; 4]);
                    continue;
                };
                let channel = |byte: u8| f32::from(byte) / 255.0;
                let alpha = if opaque { 1.0 } else { channel(a) };
                pixels.push(if opaque {
                    [channel(r), channel(g), channel(b), 1.0]
                } else if alpha > 0.0 {
                    let straight = |byte: u8| (channel(byte) / alpha).min(1.0);
                    [straight(r), straight(g), straight(b), alpha]
                } else {
                    [0.0; 4]
                });
            }
        }
        Icon {
            width: self.size,
            height: self.size,
            pixels,
        }
    }
}

/// The icon `window` has set for itself, if it has.
pub fn of(window: &Window) -> Option<OwnIcon> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        let history = states.data_map.get::<Mutex<History>>()?;
        history.lock().unwrap().last.clone()
    })
}

impl GlobalDispatch<XdgToplevelIconManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager.icon_size(WANTED_SIZE);
        manager.done();
    }
}

impl Dispatch<XdgToplevelIconManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                data_init.init(id, IconData::default());
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { toplevel, icon } => {
                let sent = match &icon {
                    Some(icon) => match freeze(icon) {
                        Ok(sent) => sent,
                        // The app has been told what it did wrong, and is on its way out.
                        Err(()) => return,
                    },
                    None => None,
                };
                state.icon_set(&toplevel, sent);
            }
            xdg_toplevel_icon_manager_v1::Request::Destroy => {}
            _ => unreachable!("the toplevel icon manager has no other requests"),
        }
    }
}

impl Dispatch<XdgToplevelIconV1, IconData> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        icon: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        data: &IconData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut draft = data.0.lock().unwrap();
        if draft.set && !matches!(request, xdg_toplevel_icon_v1::Request::Destroy) {
            icon.post_error(
                xdg_toplevel_icon_v1::Error::Immutable,
                "the icon was changed after it was set on a window",
            );
            return;
        }
        match request {
            xdg_toplevel_icon_v1::Request::SetName { icon_name } => {
                draft.name = Some(icon_name);
            }
            xdg_toplevel_icon_v1::Request::AddBuffer { buffer, scale } => {
                let Some(shape) = shape_of(&buffer) else {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::InvalidBuffer,
                        "an icon's buffer has to be a wl_shm one",
                    );
                    return;
                };
                if shape.width != shape.height {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::InvalidBuffer,
                        "an icon's buffer has to be square",
                    );
                    return;
                }
                // A second buffer of a size and scale takes the first one's place.
                let size = shape.width;
                draft
                    .buffers
                    .retain(|old| (old.size, old.scale) != (size, scale));
                draft.buffers.push(Buffer {
                    buffer,
                    size,
                    scale,
                });
            }
            xdg_toplevel_icon_v1::Request::Destroy => {}
            _ => unreachable!("a toplevel icon has no other requests"),
        }
    }
}

/// Makes `icon` unchangeable, as it is from when it's set on a window, and reads what it
/// holds: nothing for an icon with no name and no buffers, which means no icon. The buffers
/// have to be read now, since the app may destroy them as soon as it has destroyed the icon.
/// An icon with a buffer that has already gone is the app's mistake, which it's told of.
fn freeze(icon: &XdgToplevelIconV1) -> Result<Option<OwnIcon>, ()> {
    let data = icon.data::<IconData>().expect("icons are made with this");
    let mut draft = data.0.lock().unwrap();
    draft.set = true;
    let mut buffers = Vec::new();
    for Buffer {
        buffer,
        size,
        scale,
    } in &draft.buffers
    {
        let Some((stride, format, bytes)) = buffer.is_alive().then(|| copy_of(buffer)).flatten()
        else {
            icon.post_error(
                xdg_toplevel_icon_v1::Error::NoBuffer,
                "one of the icon's buffers was destroyed before the icon was",
            );
            return Err(());
        };
        buffers.push(Pixels {
            size: *size,
            scale: *scale,
            stride,
            format,
            bytes,
        });
    }
    // Sorted, so the same icon sent with its sizes in another order still counts as the same.
    buffers.sort_by_key(|pixels| (pixels.size, pixels.scale));
    let name = draft.name.clone();
    if name.is_none() && buffers.is_empty() {
        return Ok(None);
    }
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    for pixels in &buffers {
        (pixels.size, pixels.scale, pixels.stride).hash(&mut hasher);
        (pixels.format as u32).hash(&mut hasher);
        pixels.bytes.hash(&mut hasher);
    }
    let id = hasher.finish();
    Ok(Some(OwnIcon(Arc::new(Sent { name, buffers, id }))))
}

/// A wl_shm buffer's size and layout, or nothing for any other kind of buffer.
fn shape_of(buffer: &WlBuffer) -> Option<BufferData> {
    with_buffer_contents(buffer, |_, _, data| data).ok()
}

/// A wl_shm buffer's stride, format and a copy of its pixels.
fn copy_of(buffer: &WlBuffer) -> Option<(usize, wl_shm::Format, Vec<u8>)> {
    with_buffer_contents(buffer, |ptr, len, data| {
        let start = (data.offset.max(0) as usize).min(len);
        let stride = data.stride.max(0) as usize;
        let end = start
            .saturating_add(stride * data.height.max(0) as usize)
            .min(len);
        // SAFETY: Smithay hands over a pointer to `len` readable bytes of the buffer's pool
        // for as long as this closure runs, and the range is clamped to it.
        let pixels = unsafe { std::slice::from_raw_parts(ptr.add(start), end - start) };
        (stride, data.format, pixels.to_vec())
    })
    .ok()
}

impl State {
    /// Takes `sent` as the icon of the window whose toplevel is `toplevel`, or takes its icon
    /// away, and logs it. The protocol has the icon wait for the window's next commit, but a
    /// window that isn't on screen doesn't commit, and that's when a count on its icon is
    /// wanted, so it's the window's icon straight away.
    fn icon_set(&mut self, toplevel: &XdgToplevel, sent: Option<OwnIcon>) {
        // The window may not have opened yet, so it's looked up among all the toplevels, and
        // its process is asked for by its connection.
        let Some(surface) = self.xdg_shell_state.get_toplevel(toplevel) else {
            return;
        };
        let process = toplevel
            .client()
            .and_then(|client| client.get_credentials(&self.display_handle).ok())
            .map(|credentials| titlebar::process_name_of_pid(credentials.pid))
            .unwrap_or_default();

        with_states(surface.wl_surface(), |states| {
            let app_id = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|data| data.lock().ok()?.app_id.clone())
                .unwrap_or_default();

            states
                .data_map
                .insert_if_missing_threadsafe(Mutex::<History>::default);
            let history = states.data_map.get::<Mutex<History>>();
            let mut history = history.expect("just inserted").lock().unwrap();
            history.times += 1;
            let times = history.times;
            let change = if times == 1 {
                "first"
            } else if history.last == sent {
                "same as the last one"
            } else {
                "different from the last one"
            };
            match &sent {
                Some(OwnIcon(sent)) => tracing::info!(
                    app_id,
                    process,
                    name = sent.name.as_deref().unwrap_or(""),
                    buffers = describe(&sent.buffers),
                    times,
                    change,
                    "a window set its icon"
                ),
                None => {
                    tracing::info!(app_id, process, times, "a window took its icon away")
                }
            }
            history.last = sent;
        });
        self.queue_redraw();
    }
}

/// An icon's buffers as the log shows them: `32x32@1 64x64@1`.
fn describe(buffers: &[Pixels]) -> String {
    let buffers: Vec<String> = buffers
        .iter()
        .map(|pixels| format!("{0}x{0}@{1}", pixels.size, pixels.scale))
        .collect();
    buffers.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffers_colours_are_divided_by_their_alpha() {
        // Two pixels a row, with two bytes of padding after each row: half-see-through red
        // and solid blue, then nothing and solid white.
        let bytes = vec![
            0, 0, 128, 128, 255, 0, 0, 255, 9, 9, //
            0, 0, 0, 0, 255, 255, 255, 255, 9, 9,
        ];
        let pixels = Pixels {
            size: 2,
            scale: 1,
            stride: 10,
            format: wl_shm::Format::Argb8888,
            bytes,
        };
        let icon = pixels.icon();
        assert_eq!((icon.width, icon.height), (2, 2));
        let [r, g, b, a] = icon.pixels[0];
        assert!(r == 1.0 && g == 0.0 && b == 0.0 && (a - 0.5).abs() < 0.01);
        assert_eq!(icon.pixels[1], [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(icon.pixels[2], [0.0; 4]);
        assert_eq!(icon.pixels[3], [1.0; 4]);
    }
}
