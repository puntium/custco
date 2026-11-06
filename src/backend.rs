use std::time::Duration;

use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker,
            element::{
                memory::MemoryRenderBufferRenderElement, solid::SolidColorRenderElement,
                surface::WaylandSurfaceRenderElement, AsRenderElements,
            },
            gles::GlesRenderer,
        },
        winit::{WinitEvent, WinitEventLoop},
    },
    desktop::{layer_map_for_output, Space, Window},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{calloop::EventLoop, wayland_protocols::xdg::shell::server::xdg_toplevel},
    render_elements,
    utils::{Point, Rectangle, Transform},
    wayland::shell::wlr_layer::Layer,
};

use crate::{
    handles,
    layers::{ABOVE_WINDOWS, BELOW_WINDOWS},
    state::State,
    titlebar::{self, TitlebarPainter},
};

/// Whether custco is running inside another compositor. Winit is the only backend so far.
pub const NESTED: bool = true;

const REFRESH_MILLIHERTZ: i32 = 60_000;
const BACKGROUND: [f32; 4] = [0.1, 0.1, 0.12, 1.0];

render_elements! {
    pub Element<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Titlebar=MemoryRenderBufferRenderElement<GlesRenderer>,
    ResizeHandle=SolidColorRenderElement,
}

pub fn init(
    event_loop: &mut EventLoop<State>,
    state: &mut State,
    winit_events: WinitEventLoop,
) -> Result<(), Box<dyn std::error::Error>> {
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
        size: state.graphics.window_size(),
        refresh: REFRESH_MILLIHERTZ,
    };
    // Winit's GL surface is upside down relative to the output.
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(Scale::Fractional(state.graphics.scale_factor())),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let mut damage_tracker = OutputDamageTracker::from_output(&output);

    event_loop
        .handle()
        .insert_source(winit_events, move |event, _, state| match event {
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
            WinitEvent::Redraw => redraw(state, &output, &mut damage_tracker),
            WinitEvent::CloseRequested => state.loop_signal.stop(),
            WinitEvent::Focus(_) => {}
        })?;

    Ok(())
}

fn redraw(state: &mut State, output: &Output, damage_tracker: &mut OutputDamageTracker) {
    let size = state.graphics.window_size();
    state.refresh_layer_focus();
    state.refresh_idle_inhibitors();
    state.update_resize_handles();

    {
        let (renderer, mut framebuffer) = match state.graphics.bind() {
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
            output.current_scale().fractional_scale(),
        );
        if let Err(error) =
            damage_tracker.render_output(renderer, &mut framebuffer, 0, &elements, BACKGROUND)
        {
            tracing::error!(?error, "failed to render the output");
        }
    }

    if let Err(error) = state.graphics.submit(Some(&[Rectangle::from_size(size)])) {
        tracing::error!(%error, "failed to submit the frame");
    }

    for window in state.space.elements() {
        window.send_frame(
            output,
            state.start_time.elapsed(),
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }
    for layer in layer_map_for_output(output).layers() {
        layer.send_frame(
            output,
            state.start_time.elapsed(),
            Some(Duration::ZERO),
            |_, _| Some(output.clone()),
        );
    }

    state.space.refresh();
    layer_map_for_output(output).cleanup();
    state.popups.cleanup();
    let _ = state.display_handle.flush_clients();
    state.graphics.window().request_redraw();
}

/// Builds the scene front to back. Each title bar sits directly below its own window, so that
/// a window stacked above it covers both.
fn scene_elements(
    renderer: &mut GlesRenderer,
    space: &Space<Window>,
    output: &Output,
    painter: &mut TitlebarPainter,
    scale: f64,
) -> Vec<Element> {
    let mut elements = layer_elements(renderer, output, &ABOVE_WINDOWS, scale);

    for window in space.elements().rev() {
        let Some(location) = space.element_location(window) else {
            continue;
        };
        let geometry = window.geometry();
        if geometry.size.w <= 0 || geometry.size.h <= 0 {
            continue;
        }

        let surface_origin: Point<i32, _> =
            (location - geometry.loc).to_physical_precise_round(scale);
        elements.extend(
            AsRenderElements::<GlesRenderer>::render_elements::<Element>(
                window,
                renderer,
                surface_origin,
                scale.into(),
                1.0,
            ),
        );

        let bar_location = location - Point::from((0, titlebar::TITLEBAR_HEIGHT));
        match painter.element(
            renderer,
            window,
            bar_location.to_physical_precise_round(scale),
            is_activated(window),
            scale,
        ) {
            Ok(element) => elements.push(element.into()),
            Err(error) => tracing::error!(?error, "failed to draw a title bar"),
        }

        let frame = Rectangle::new(
            bar_location,
            (geometry.size.w, geometry.size.h + titlebar::TITLEBAR_HEIGHT).into(),
        );
        elements.extend(
            handles::elements(window, frame, scale)
                .into_iter()
                .map(Element::from),
        );
    }

    elements.extend(layer_elements(renderer, output, &BELOW_WINDOWS, scale));
    elements
}

fn layer_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    layers: &[Layer],
    scale: f64,
) -> Vec<Element> {
    let map = layer_map_for_output(output);
    let mut elements = Vec::new();

    for layer in layers.iter().flat_map(|&layer| map.layers_on(layer).rev()) {
        let Some(geometry) = map.layer_geometry(layer) else {
            continue;
        };
        elements.extend(
            AsRenderElements::<GlesRenderer>::render_elements::<Element>(
                layer,
                renderer,
                geometry.loc.to_physical_precise_round(scale),
                scale.into(),
                1.0,
            ),
        );
    }

    elements
}

/// Keyboard focus isn't enough here, because a window's open menu takes it from the window.
fn is_activated(window: &Window) -> bool {
    window.toplevel().is_some_and(|toplevel| {
        toplevel.with_pending_state(|state| state.states.contains(xdg_toplevel::State::Activated))
    })
}
