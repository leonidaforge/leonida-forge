//! Minimal interactive world viewer built on the runtime scene loader.
//!
//! The game data is loaded on GPUI's background executor. The wgpu renderer
//! owns an offscreen surface on its own thread and sends BGRA frames to GPUI,
//! which is the same transport the application viewport uses.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use gpui::{
    App, Bounds, Corners, DevicePixels, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent,
    Pixels, Point, RenderImage, ScrollEvent, Size, TitlebarOptions, Window, WindowBounds,
    WindowOptions, canvas, div, prelude::*, px, rgb, size,
};
use image::{Frame as ImageFrame, RgbaImage};
use lforge_renderer::{Background, Frame, OrbitCamera, Renderer};
use lforge_scene::{Aabb, Scene};
use lforge_world_runtime::{
    DiscoveryLimits, ProbeRequest, SceneFilter, SceneProbe, WorldSceneRequest, load,
};

const ORBIT_RADIANS_PER_PIXEL: f32 = 0.008;
const ZOOM_PER_PIXEL: f32 = 0.0025;

#[derive(Clone)]
struct Options {
    game_root: PathBuf,
    archive: String,
    at: [f32; 3],
    radius: f32,
    textures: bool,
}

struct Drag {
    button: MouseButton,
    origin: Point<Pixels>,
}

struct Request {
    generation: u64,
    size: Size<DevicePixels>,
    camera: OrbitCamera,
}

enum Response {
    Ready(String),
    Frame(Frame),
    Failed(String),
}

struct WorldViewer {
    camera: OrbitCamera,
    bounds: Aabb,
    size: Size<DevicePixels>,
    image: Option<Arc<RenderImage>>,
    stale_images: Vec<Arc<RenderImage>>,
    drag: Option<Drag>,
    status: String,
    render_tx: Option<mpsc::Sender<Request>>,
    submitted: u64,
    framed: bool,
    cancel: Arc<AtomicBool>,
}

impl WorldViewer {
    fn new(options: Options, _window: &mut Window, cx: &mut gpui::Context<Self>) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let request = build_request(&options);
        let load_cancel = cancel.clone();
        let work = cx.background_spawn(async move { load(&request, &load_cancel) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| this.apply(result, cx)).ok();
        })
        .detach();

        Self {
            camera: OrbitCamera::framing(Aabb::EMPTY.sanitized(), 1.0),
            bounds: Aabb::EMPTY,
            size: Size::default(),
            image: None,
            stale_images: Vec::new(),
            drag: None,
            status: "Loading world data from the game...".into(),
            render_tx: None,
            submitted: 0,
            framed: false,
            cancel,
        }
    }

    fn apply(
        &mut self,
        result: Result<lforge_world_runtime::WorldScene, lforge_world_runtime::LoadError>,
        cx: &mut gpui::Context<Self>,
    ) {
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(error) => {
                self.status = format!("World load failed: {error}");
                cx.notify();
                return;
            }
        };
        let scene = Arc::new(loaded.scene);
        let bounds = scene.bounds.sanitized();
        self.status = format!(
            "{} placed, {} unique assets, {} vertices, {} triangles",
            loaded.counts.placed,
            loaded.counts.unique_assets,
            scene.vertex_count(),
            scene.triangle_count()
        );
        self.bounds = bounds;
        self.camera = OrbitCamera::framing(bounds, 1.0);
        self.status.push_str("; preparing renderer");

        let (tx, rx) = mpsc::channel::<Request>();
        let (response_tx, response_rx) = mpsc::channel::<Response>();
        if let Err(error) = std::thread::Builder::new()
            .name("world-viewer-render".into())
            .spawn(move || render_loop(scene, rx, response_tx))
        {
            self.status = format!("Renderer thread failed to start: {error}");
            cx.notify();
            return;
        }
        self.render_tx = Some(tx);
        let poll = cx.spawn(async move |this, cx| {
            loop {
                loop {
                    let response = match response_rx.try_recv() {
                        Ok(response) => response,
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                    };
                    let result = match response {
                        Response::Ready(adapter) => this.update(cx, |this, cx| {
                            this.status = format!("Renderer ready: {adapter}");
                            cx.notify();
                        }),
                        Response::Frame(frame) => this.update(cx, |this, cx| {
                            let image = to_render_image(frame);
                            this.stale_images.extend(this.image.replace(image));
                            cx.notify();
                        }),
                        Response::Failed(error) => this.update(cx, |this, cx| {
                            this.status = error;
                            this.render_tx = None;
                            cx.notify();
                        }),
                    };
                    if result.is_err() {
                        return;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
        });
        poll.detach();
        self.request_frame();
        cx.notify();
    }

    fn request_frame(&mut self) {
        if self.size.width.0 <= 0 || self.size.height.0 <= 0 {
            return;
        }
        let Some(tx) = &self.render_tx else {
            return;
        };
        self.submitted = self.submitted.wrapping_add(1);
        let _ = tx.send(Request {
            generation: self.submitted,
            size: self.size,
            camera: self.camera,
        });
    }

    fn resize(&mut self, size: Size<DevicePixels>, cx: &mut gpui::Context<Self>) {
        if self.size == size {
            return;
        }
        self.size = size;
        if !self.framed && size.width.0 > 0 && size.height.0 > 0 {
            self.camera =
                OrbitCamera::framing(self.bounds, size.width.0 as f32 / size.height.0 as f32);
            self.framed = true;
        }
        self.request_frame();
        cx.notify();
    }

    fn drag_to(&mut self, position: Point<Pixels>, scale_factor: f32) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let delta = position - drag.origin;
        self.drag = Some(Drag {
            origin: position,
            ..drag
        });
        match drag.button {
            MouseButton::Left => self.camera.orbit(
                -f32::from(delta.x) * ORBIT_RADIANS_PER_PIXEL,
                f32::from(delta.y) * ORBIT_RADIANS_PER_PIXEL,
            ),
            MouseButton::Middle => {
                let height = self.size.height.0 as f32 / scale_factor.max(0.01);
                self.camera
                    .pan(f32::from(delta.x), f32::from(delta.y), height);
            }
            _ => {}
        }
        self.request_frame();
    }

    fn scroll(&mut self, event: &ScrollEvent, window: &Window) {
        let delta = f32::from(event.delta.pixel_delta(window.line_height()).y);
        self.camera.zoom((-delta * ZOOM_PER_PIXEL).exp());
        self.request_frame();
    }
}

impl Drop for WorldViewer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.render_tx = None;
    }
}

impl gpui::Render for WorldViewer {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        for image in self.stale_images.drain(..) {
            if let Err(error) = window.drop_image(image) {
                log::error!("failed to release world frame: {error}");
            }
        }
        div()
            .id("world-viewer")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x101014))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.drag = Some(Drag {
                        button: MouseButton::Left,
                        origin: event.position,
                    });
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.drag = Some(Drag {
                        button: MouseButton::Middle,
                        origin: event.position,
                    });
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
                this.drag_to(event.position, window.scale_factor());
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_scroll(cx.listener(|this, event, window, _| this.scroll(event, window)))
            .child(viewport_canvas(cx.entity(), self.image.clone()))
            .child(
                div()
                    .absolute()
                    .left(px(12.))
                    .top(px(12.))
                    .text_color(rgb(0xD8D8E0))
                    .child(self.status.clone()),
            )
    }
}

fn viewport_canvas(
    viewer: gpui::Entity<WorldViewer>,
    image: Option<Arc<RenderImage>>,
) -> impl IntoElement {
    canvas(
        {
            let resize_viewer = viewer.clone();
            move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
                let scale = window.scale_factor();
                let scaled = bounds.size.scale(scale);
                let size = size(
                    DevicePixels(scaled.width.0.round() as i32),
                    DevicePixels(scaled.height.0.round() as i32),
                );
                resize_viewer.update(cx, |viewer, cx| viewer.resize(size, cx));
            }
        },
        move |bounds, (), window, _| {
            if let Some(image) = image.as_ref()
                && let Err(error) =
                    window.paint_image(bounds, bounds, Corners::default(), image.clone(), 0, false)
            {
                log::error!("failed to paint world frame: {error}");
            }
            let viewer = viewer.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let scale = window.scale_factor();
                    viewer.update(cx, |viewer, _| viewer.drag_to(event.position, scale));
                }
            });
        },
    )
    .size_full()
}

fn render_loop(
    scene: Arc<Scene>,
    requests: mpsc::Receiver<Request>,
    responses: mpsc::Sender<Response>,
) {
    let mut renderer = match Renderer::new() {
        Ok(renderer) => renderer,
        Err(error) => {
            let _ = responses.send(Response::Failed(format!("renderer unavailable: {error}")));
            return;
        }
    };
    let info = renderer.adapter_info();
    let gpu = match renderer.upload_scene(&scene) {
        Ok(gpu) => gpu,
        Err(error) => {
            let _ = responses.send(Response::Failed(format!("scene upload failed: {error}")));
            return;
        }
    };
    if responses.send(Response::Ready(info.name.clone())).is_err() {
        return;
    }
    while let Ok(request) = requests.recv() {
        let width = request.size.width.0.max(1) as u32;
        let height = request.size.height.0.max(1) as u32;
        match renderer.render(&gpu, &request.camera, width, height, Background::DARK) {
            Ok(frame) => {
                if responses.send(Response::Frame(frame)).is_err() {
                    return;
                }
            }
            Err(error) => {
                let _ = responses.send(Response::Failed(error.to_string()));
                return;
            }
        }
        let _ = request.generation;
    }
}

fn to_render_image(frame: Frame) -> Arc<RenderImage> {
    let buffer = RgbaImage::from_raw(frame.width, frame.height, frame.to_bgra8())
        .expect("renderer returns width * height * 4 bytes");
    Arc::new(RenderImage::new([ImageFrame::new(buffer)]))
}

fn build_request(options: &Options) -> WorldSceneRequest {
    let executable = options.game_root.join("game_scarlett_master.exe");
    WorldSceneRequest {
        probes: vec![SceneProbe {
            request: ProbeRequest {
                archive: PathBuf::from(&options.archive),
                at: options.at,
                radius: options.radius,
                executable: Some(executable.clone()),
                limits: DiscoveryLimits {
                    max_archives: 512,
                    max_maps: 64,
                    max_support_decoded_bytes: 512 * 1024 * 1024,
                    ..DiscoveryLimits::default()
                },
                content: lforge_world_runtime::ContentSelection::Streamed,
            },
            filter: SceneFilter::default(),
        }],
        archive_root: options.game_root.join("levels.rpf"),
        executable,
        max_asset_bytes: 64 * 1024 * 1024,
        max_decoded_bytes: 1024 * 1024 * 1024,
        texture_root: options.textures.then(|| options.game_root.clone()),
        scene_limits: lforge_world_runtime::SceneLimits::default(),
    }
}

fn parse_options() -> Result<Options, Box<dyn std::error::Error>> {
    let mut options = Options {
        game_root: std::env::var_os("GTA6_ROOT")
            .map(PathBuf::from)
            .unwrap_or_default(),
        archive: String::new(),
        at: [1890.0, 1160.0, 4.8],
        radius: 40.0,
        textures: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--game-root" => {
                options.game_root = args.next().ok_or("--game-root needs a path")?.into()
            }
            "--archive" => options.archive = args.next().ok_or("--archive needs a path")?,
            "--at" => options.at = vector3(&args.next().ok_or("--at needs x,y,z")?)?,
            "--radius" => options.radius = args.next().ok_or("--radius needs a value")?.parse()?,
            "--textures" => options.textures = true,
            other => return Err(format!("unexpected argument {other}").into()),
        }
    }
    if !options.game_root.is_dir() {
        return Err(format!("game root does not exist: {}", options.game_root.display()).into());
    }
    if options.archive.is_empty() {
        return Err("--archive is required".into());
    }
    Ok(options)
}

fn vector3(text: &str) -> Result<[f32; 3], Box<dyn std::error::Error>> {
    let mut values = text.split(',').map(str::trim).map(str::parse::<f32>);
    let value = [
        values.next().ok_or("missing x")??,
        values.next().ok_or("missing y")??,
        values.next().ok_or("missing z")??,
    ];
    if values.next().is_some() {
        return Err("expected exactly three components".into());
    }
    Ok(value)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    let options = parse_options()?;
    gpui_platform::application().run(move |cx| {
        let options = options.clone();
        let window = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1280.), px(720.)),
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Leonida Forge world".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(640.), px(360.))),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| WorldViewer::new(options, window, cx)),
        );
        match window {
            Ok(_) => cx.activate(true),
            Err(error) => {
                log::error!("failed to open world viewer: {error}");
                cx.quit();
            }
        }
    });
    Ok(())
}
