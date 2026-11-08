use smithay::{
    backend::{
        renderer::damage::OutputDamageTracker,
        winit::{self, WinitEvent},
    },
    desktop::layer_map_for_output,
    input::pointer::{CursorIcon, CursorImageStatus},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{calloop::EventLoop, wayland_server::Display},
    utils::{Rectangle, Transform},
};

use super::{scene_elements, shortcuts_inhibit::ShortcutsInhibit, Backend, BACKGROUND};
use crate::state::State;

const REFRESH_MILLIHERTZ: i32 = 60_000;

/// Starts custco as a window inside the compositor it was run from.
pub fn start(
    event_loop: &mut EventLoop<'static, State>,
    display: Display<State>,
) -> Result<State, Box<dyn std::error::Error>> {
    let (graphics, winit_events) = winit::init()?;
    let size = graphics.window_size();
    let scale = graphics.scale_factor();
    let mut shortcuts_inhibit = ShortcutsInhibit::new(graphics.window());
    let mut state = State::new(event_loop, display, Backend::Nested(Box::new(graphics)));

    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "custco".into(),
            model: "nested".into(),
        },
    );
    output.create_global::<State>(&state.display_handle);

    let mode = Mode {
        size,
        refresh: REFRESH_MILLIHERTZ,
    };
    // Winit's GL surface is upside down relative to the output.
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(Scale::Fractional(scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    state.space.map_output(&output, (0, 0));

    let mut damage_tracker = OutputDamageTracker::from_output(&output);
    let mut host_cursor = CursorIcon::Default;

    event_loop
        .handle()
        .insert_source(winit_events, move |event, _, state| {
            if let Some(inhibit) = &mut shortcuts_inhibit {
                inhibit.dispatch();
            }
            match event {
                WinitEvent::Resized { size, scale_factor } => {
                    let mode = Mode {
                        size,
                        refresh: REFRESH_MILLIHERTZ,
                    };
                    output.change_current_state(
                        Some(mode),
                        None,
                        Some(Scale::Fractional(scale_factor)),
                        None,
                    );
                    output.set_preferred(mode);
                    layer_map_for_output(&output).arrange();
                }
                WinitEvent::Input(event) => state.process_input_event(event),
                WinitEvent::Redraw => redraw(state, &output, &mut damage_tracker, &mut host_cursor),
                WinitEvent::CloseRequested => state.loop_signal.stop(),
                WinitEvent::Focus(_) => {}
            }
        })?;

    Ok(state)
}

fn redraw(
    state: &mut State,
    output: &Output,
    damage_tracker: &mut OutputDamageTracker,
    host_cursor: &mut CursorIcon,
) {
    state.before_frame();
    // Clients' cursors aren't passed on to the host, but custco's own named ones are.
    let cursor = match state.cursor_image() {
        CursorImageStatus::Named(icon) => icon,
        _ => CursorIcon::Default,
    };
    let scroll_movable = state.scroll_movable_window();
    let close_button = state.close_button_look();

    let Backend::Nested(graphics) = &mut state.backend else {
        unreachable!("only the nested backend draws this way");
    };
    let size = graphics.window_size();
    if cursor != *host_cursor {
        graphics.window().set_cursor(cursor);
        *host_cursor = cursor;
    }

    {
        let (renderer, mut framebuffer) = match graphics.bind() {
            Ok(bound) => bound,
            Err(error) => {
                tracing::error!(%error, "failed to bind the framebuffer");
                return;
            }
        };
        let elements = scene_elements(
            renderer,
            &state.space,
            output,
            &mut state.titlebar_painter,
            scroll_movable.as_ref(),
            close_button.as_ref(),
            output.current_scale().fractional_scale(),
        );
        if let Err(error) =
            damage_tracker.render_output(renderer, &mut framebuffer, 0, &elements, BACKGROUND)
        {
            tracing::error!(?error, "failed to render the output");
        }
    }

    if let Err(error) = graphics.submit(Some(&[Rectangle::from_size(size)])) {
        tracing::error!(%error, "failed to submit the frame");
    }
    graphics.window().request_redraw();

    state.after_frame(output);
}
