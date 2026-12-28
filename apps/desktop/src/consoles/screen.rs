//! A remote picture with its mouse and keyboard. Only what has changed goes to the graphics card.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use iced::advanced::graphics::Viewport;
use iced::advanced::image::{self, Renderer as _};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer, widget};
use iced::keyboard::key::{Code, Physical};
use iced::widget::shader::{Pipeline, Primitive};
use iced::{Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, keyboard, mouse};
use iced::{wgpu, window};
use iced_wgpu::primitive::Renderer as _;
use whiter_console::{Area, Buttons, Picture, Scancode, ScreenInput};

use super::{Session, keys};
use crate::app;

/// As long as something moves, and a while after that.
const FAST: Duration = Duration::from_millis(16);
const SLOW: Duration = Duration::from_millis(60);
const QUIET: Duration = Duration::from_secs(1);
/// A window that is being resized does not ask for every size in between.
const SETTLED: Duration = Duration::from_millis(400);

/// What the view and the graphics card know about the same picture.
pub struct Shared {
    key: u64,
    /// Pixels of the monitor for one of the window, as the bits of a number.
    scale: AtomicU32,
}

impl Default for Shared {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self {
            key: NEXT.fetch_add(1, Ordering::Relaxed),
            scale: AtomicU32::new(1.0_f32.to_bits()),
        }
    }
}

pub struct View {
    session: Session,
    shared: Arc<Shared>,
    id: window::Id,
    /// The other side draws its pointer itself.
    draws_pointer: bool,
}

impl View {
    pub fn new(session: Session, shared: Arc<Shared>, id: window::Id, draws_pointer: bool) -> Self {
        Self {
            session,
            shared,
            id,
            draws_pointer,
        }
    }

    fn picture_size(&self) -> (usize, usize) {
        let screen = &self.session.0.screen;
        screen.with_picture(|picture| (picture.width(), picture.height()))
    }

    fn send(&self, input: ScreenInput) {
        self.session.0.send(input);
    }

    fn release_all(&self, state: &mut State) {
        for scancode in state.pressed.drain() {
            self.send(ScreenInput::Key {
                scancode,
                pressed: false,
            });
        }
    }
}

struct State {
    revision: u64,
    changed: Instant,
    pressed: HashSet<Scancode>,
    buttons: Buttons,
    wheel: (f32, f32),
    /// Size of the window that the other side should have, and since when.
    wanted: Option<((u16, u16), Instant)>,
    asked: Option<(u16, u16)>,
    /// Only for computers without a usable graphics card.
    copy: Option<image::Handle>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            revision: 0,
            changed: Instant::now(),
            pressed: HashSet::new(),
            buttons: Buttons::default(),
            wheel: (0.0, 0.0),
            wanted: None,
            asked: None,
            copy: None,
        }
    }
}

/// Where the picture is, as large as possible without a change of its form. It is not enlarged
/// if it nearly fits, which would only blur it.
fn fit(bounds: Rectangle, picture: (usize, usize), scale: f32) -> Rectangle {
    let (width, height) = (picture.0 as f32 / scale, picture.1 as f32 / scale);
    if width < 1.0 || height < 1.0 {
        return bounds;
    }
    let factor = (bounds.width / width).min(bounds.height / height);
    let factor = if (1.0..1.02).contains(&factor) {
        1.0
    } else {
        factor
    };
    let size = Size::new(width * factor, height * factor);
    // Whole pixels of the monitor.
    let whole = |value: f32| (value * scale).round() / scale;
    let at = Point::new(
        whole(bounds.x + (bounds.width - size.width) / 2.0),
        whole(bounds.y + (bounds.height - size.height) / 2.0),
    );
    Rectangle::new(at, size)
}

/// Position in the picture.
fn locate(shown: Rectangle, picture: (usize, usize), pointer: Point) -> (u16, u16) {
    let along = |pointer: f32, start: f32, length: f32, pixels: usize| {
        let share = ((pointer - start) / length.max(1.0)).clamp(0.0, 1.0);
        let last = pixels.saturating_sub(1);
        u16::try_from(((share * pixels as f32) as usize).min(last)).unwrap_or(u16::MAX)
    };
    (
        along(pointer.x, shown.x, shown.width, picture.0),
        along(pointer.y, shown.y, shown.height, picture.1),
    )
}

impl Widget<app::Message, Theme, Renderer> for View {
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<State>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _: &mut widget::Tree,
        _: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Length::Fill, Length::Fill)
    }

    fn update(
        &mut self,
        tree: &mut widget::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, app::Message>,
        _: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let scale = f32::from_bits(self.shared.scale.load(Ordering::Relaxed));
        let bounds = layout.bounds();
        match event {
            Event::Window(window::Event::RedrawRequested(now)) => {
                let revision = self.session.0.screen.state().revision;
                if revision != state.revision {
                    state.revision = revision;
                    state.changed = *now;
                    if let Renderer::Secondary(_) = renderer {
                        state.copy = Some(self.session.0.screen.with_picture(copy));
                    }
                }
                let is_quiet = now.saturating_duration_since(state.changed) > QUIET;
                shell.request_redraw_at(*now + if is_quiet { SLOW } else { FAST });

                let pixels = |length: f32| (length * scale).round().clamp(200.0, 8192.0) as u16;
                // An odd width is refused by some.
                let size = (pixels(bounds.width) & !1, pixels(bounds.height) & !1);
                match state.wanted {
                    Some((wanted, since)) if wanted == size => {
                        let is_settled = now.saturating_duration_since(since) > SETTLED;
                        if is_settled && state.asked != Some(size) {
                            state.asked = Some(size);
                            let (width, height) = size;
                            self.send(ScreenInput::Resize { width, height });
                        }
                    }
                    _ => state.wanted = Some((size, *now)),
                }
            }
            Event::Window(window::Event::Focused) => {
                shell.publish(app::Message::Console(self.id, super::Event::Focused));
            }
            Event::Window(window::Event::Unfocused) => self.release_all(state),
            Event::Mouse(event) => {
                let picture = self.picture_size();
                let shown = fit(bounds, picture, scale);
                let is_over = cursor.is_over(bounds);
                match event {
                    mouse::Event::CursorMoved { .. } => {}
                    mouse::Event::ButtonPressed(button) if is_over => {
                        press(&mut state.buttons, *button, true);
                    }
                    mouse::Event::ButtonReleased(button) => {
                        press(&mut state.buttons, *button, false);
                    }
                    mouse::Event::WheelScrolled { delta } if is_over => {
                        let (x, y) = match delta {
                            mouse::ScrollDelta::Lines { x, y } => (*x, *y),
                            mouse::ScrollDelta::Pixels { x, y } => (*x / 60.0, *y / 60.0),
                        };
                        state.wheel = (state.wheel.0 + x, state.wheel.1 + y);
                        let steps = (state.wheel.0.trunc(), state.wheel.1.trunc());
                        state.wheel = (state.wheel.0 - steps.0, state.wheel.1 - steps.1);
                        if steps != (0.0, 0.0) {
                            self.send(ScreenInput::Wheel {
                                horizontal: steps.0 as i8,
                                vertical: steps.1 as i8,
                            });
                        }
                        shell.capture_event();
                        return;
                    }
                    _ => return,
                }
                if let Some(pointer) = cursor.position()
                    && (is_over || state.buttons != Buttons::default())
                {
                    let (x, y) = locate(shown, picture, pointer);
                    self.send(ScreenInput::Pointer {
                        x,
                        y,
                        buttons: state.buttons,
                    });
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                physical_key: Physical::Code(code),
                modifiers,
                ..
            }) => {
                if *code == Code::Enter && modifiers.control() && modifiers.alt() {
                    self.release_all(state);
                    let toggle = super::Event::Fullscreen;
                    shell.publish(app::Message::Console(self.id, toggle));
                } else if let Some(scancode) = keys::scancode(*code) {
                    state.pressed.insert(scancode);
                    self.send(ScreenInput::Key {
                        scancode,
                        pressed: true,
                    });
                }
                shell.capture_event();
            }
            Event::Keyboard(keyboard::Event::KeyReleased {
                physical_key: Physical::Code(code),
                ..
            }) => {
                if let Some(scancode) = keys::scancode(*code)
                    && state.pressed.remove(&scancode)
                {
                    self.send(ScreenInput::Key {
                        scancode,
                        pressed: false,
                    });
                }
                shell.capture_event();
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        tree: &widget::Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
        let scale = f32::from_bits(self.shared.scale.load(Ordering::Relaxed));
        let shown = fit(layout.bounds(), self.picture_size(), scale);
        match renderer {
            Renderer::Primary(_) => renderer.draw_primitive(
                shown,
                Shown {
                    session: self.session.clone(),
                    shared: Arc::clone(&self.shared),
                },
            ),
            Renderer::Secondary(_) => {
                let state = tree.state.downcast_ref::<State>();
                if let Some(copy) = &state.copy {
                    renderer.draw_image(image::Image::new(copy.clone()), shown, layout.bounds());
                }
            }
        }
    }

    fn mouse_interaction(
        &self,
        _: &widget::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &Renderer,
    ) -> mouse::Interaction {
        if self.draws_pointer && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Hidden
        } else {
            mouse::Interaction::None
        }
    }
}

impl From<View> for Element<'_, app::Message> {
    fn from(view: View) -> Self {
        Self::new(view)
    }
}

fn press(buttons: &mut Buttons, button: mouse::Button, is_pressed: bool) {
    match button {
        mouse::Button::Left => buttons.left = is_pressed,
        mouse::Button::Middle => buttons.middle = is_pressed,
        mouse::Button::Right => buttons.right = is_pressed,
        _ => {}
    }
}

fn copy(picture: &mut Picture) -> image::Handle {
    let size = |length| u32::try_from(length).unwrap_or(0);
    let pixels = picture.pixels().to_vec();
    image::Handle::from_rgba(size(picture.width()), size(picture.height()), pixels)
}

/// The picture on its way to the graphics card.
struct Shown {
    session: Session,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Shown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shown({})", self.shared.key)
    }
}

struct Texture {
    size: (u32, u32),
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
    /// All windows share the painter, so that the one that shows this decides how long it lives.
    owner: Weak<Shared>,
}

/// Draws rectangles with a picture on them.
struct Painter {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
    /// By the key of the window.
    textures: HashMap<u64, Texture>,
}

const SHADER: &str = "
struct Corner {
    @builtin(position) position: vec4<f32>,
    @location(0) place: vec2<f32>,
}

@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var pixels: sampler;

@vertex
fn corner(@builtin(vertex_index) index: u32) -> Corner {
    let place = vec2<f32>(f32(index & 1u), f32(index >> 1u));
    let position = vec4<f32>(place.x * 2.0 - 1.0, 1.0 - place.y * 2.0, 0.0, 1.0);
    return Corner(position, place);
}

@fragment
fn paint(corner: Corner) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(picture, pixels, corner.place).rgb, 1.0);
}
";

impl Pipeline for Painter {
    fn new(device: &wgpu::Device, _: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("console"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("console"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("console"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("console"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("corner"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("paint"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(format.into())],
            }),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("console"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        Self {
            pipeline,
            layout,
            sampler,
            // The numbers mean the same on both sides.
            format: if format.is_srgb() {
                wgpu::TextureFormat::Rgba8UnormSrgb
            } else {
                wgpu::TextureFormat::Rgba8Unorm
            },
            textures: HashMap::new(),
        }
    }

    /// Forgets the pictures of closed windows.
    fn trim(&mut self) {
        self.textures
            .retain(|_, texture| texture.owner.strong_count() > 0);
    }
}

impl Painter {
    fn create(&self, device: &wgpu::Device, owner: &Arc<Shared>, size: (u32, u32)) -> Texture {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("console"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("console"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        Texture {
            size,
            texture,
            binding,
            owner: Arc::downgrade(owner),
        }
    }
}

fn upload(queue: &wgpu::Queue, texture: &wgpu::Texture, picture: &Picture, area: Area) {
    let row = picture.width() * 4;
    let start = area.y * row + area.x * 4;
    let end = (area.y + area.height).saturating_sub(1) * row + (area.x + area.width) * 4;
    let size = |length| u32::try_from(length).unwrap_or(0);
    let Some(pixels) = picture.pixels().get(start..end) else {
        return;
    };
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: size(area.x),
                y: size(area.y),
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size(row)),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: size(area.width),
            height: size(area.height),
            depth_or_array_layers: 1,
        },
    );
}

impl Primitive for Shown {
    type Pipeline = Painter;

    fn prepare(
        &self,
        painter: &mut Painter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &Rectangle,
        viewport: &Viewport,
    ) {
        let scale = viewport.scale_factor();
        self.shared.scale.store(scale.to_bits(), Ordering::Relaxed);
        self.session.0.screen.with_picture(|picture| {
            let limit = device.limits().max_texture_dimension_2d;
            let size = |length| u32::try_from(length).unwrap_or(u32::MAX);
            let size = (size(picture.width()), size(picture.height()));
            if size.0 == 0 || size.1 == 0 || size.0 > limit || size.1 > limit {
                return;
            }
            let whole = Area {
                x: 0,
                y: 0,
                width: picture.width(),
                height: picture.height(),
            };
            let mut changes = picture.take_changes();
            let known = painter.textures.get(&self.shared.key);
            let is_known = known.is_some_and(|known| known.size == size);
            if !is_known {
                let texture = painter.create(device, &self.shared, size);
                painter.textures.insert(self.shared.key, texture);
                changes = Some(whole);
            }
            if let Some(texture) = painter.textures.get_mut(&self.shared.key)
                && let Some(area) = changes
            {
                upload(queue, &texture.texture, picture, area);
            }
        });
    }

    fn draw(&self, painter: &Painter, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some(texture) = painter.textures.get(&self.shared.key) {
            pass.set_pipeline(&painter.pipeline);
            pass.set_bind_group(0, &texture.binding, &[]);
            pass.draw(0..4, 0..1);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_is_where_the_picture_is() {
        let bounds = Rectangle::new(Point::new(0.0, 40.0), Size::new(1000.0, 500.0));
        let picture = (800, 600);
        let shown = fit(bounds, picture, 1.0);
        assert_eq!(shown.height, 500.0);
        assert!(shown.x > 150.0);
        assert_eq!(locate(shown, picture, shown.center()), (400, 300));
        assert_eq!(locate(shown, picture, Point::ORIGIN), (0, 0));
        assert_eq!(
            locate(shown, picture, Point::new(5000.0, 5000.0)),
            (799, 599)
        );
        // On a monitor with small pixels the same picture needs less space.
        let small = Rectangle::with_size(Size::new(400.0, 300.0));
        assert_eq!(fit(small, picture, 2.0), small);
    }
}
