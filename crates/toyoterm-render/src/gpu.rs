use super::*;

#[derive(Clone, Debug, Default)]
pub(super) struct DeviceLossState(Arc<AtomicBool>);

impl DeviceLossState {
    pub(super) fn mark_lost(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(super) fn take_lost(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PaneTextPlacement {
    pub(super) bounds: PaneRect,
    pub(super) text_left: f32,
    pub(super) text_top: f32,
    pub(super) cursor_left: f32,
    pub(super) cursor_top: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SurfaceResize {
    Suspend,
    Configure { width: u32, height: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SurfaceRecoveryAction {
    Skip,
    Reconfigure,
    Recreate,
    Fail,
}

pub(super) struct AcquiredFrame<T> {
    pub(super) texture: T,
    pub(super) suboptimal: bool,
}

pub(super) enum FrameStart<T> {
    Acquired(AcquiredFrame<T>),
    Unavailable(SurfaceRecoveryAction),
}

fn surface_frame_start(status: CurrentSurfaceTexture) -> FrameStart<wgpu::SurfaceTexture> {
    match status {
        CurrentSurfaceTexture::Success(texture) => FrameStart::Acquired(AcquiredFrame {
            texture,
            suboptimal: false,
        }),
        CurrentSurfaceTexture::Suboptimal(texture) => FrameStart::Acquired(AcquiredFrame {
            texture,
            suboptimal: true,
        }),
        status => FrameStart::Unavailable(
            surface_recovery_action(&status)
                .expect("non-frame surface status has a recovery action"),
        ),
    }
}

pub(super) fn after_surface_acquisition<T, R>(
    start: FrameStart<T>,
    render: impl FnOnce(AcquiredFrame<T>) -> R,
) -> Result<R, SurfaceRecoveryAction> {
    match start {
        FrameStart::Acquired(frame) => Ok(render(frame)),
        FrameStart::Unavailable(action) => Err(action),
    }
}

#[derive(Debug)]
pub struct RenderError {
    operation: &'static str,
    message: String,
}

impl RenderError {
    pub(super) fn new(operation: &'static str, error: impl fmt::Display) -> Self {
        Self {
            operation,
            message: error.to_string(),
        }
    }

    pub fn operation(&self) -> &'static str {
        self.operation
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.operation, self.message)
    }
}

impl std::error::Error for RenderError {}

pub struct GpuRenderer {
    instance: Instance,
    window: Arc<Window>,
    surface: Surface<'static>,
    device: Device,
    queue: Queue,
    device_loss: DeviceLossState,
    configuration: SurfaceConfiguration,
    supported_alpha_modes: Vec<CompositeAlphaMode>,
    suspended: bool,
    clear_color: Color,
    font_system: FontSystem,
    swash_cache: SwashCache,
    viewport: Viewport,
    text_atlas: TextAtlas,
    text_renderer: TextRenderer,
    selector_text_renderer: TextRenderer,
    ui_pipeline: RenderPipeline,
    inactive_window_pipeline: RenderPipeline,
    transparent_cell_pipeline: RenderPipeline,
    background: Option<background::GpuBackground>,
    panes: HashMap<PaneId, PaneBuffers>,
    tabs: HashMap<TabId, TabBuffer>,
    workspaces: HashMap<WorkspaceId, TabBuffer>,
    search: OverlayBuffer,
    selector: SelectorBuffer,
    status_bars: Vec<StatusBarBuffer>,
    config_error: ConfigErrorBuffers,
    preedit: Buffer,
    has_preedit: bool,
    preedit_text: String,
    preedit_layout: Option<TextLayout>,
    style: RenderStyle,
}

struct TabBuffer {
    text: Buffer,
    rect: PaneRect,
    active: bool,
    background: Option<[u8; 3]>,
    indicator: Option<[u8; 3]>,
    cached_title: String,
    cached_status: Option<String>,
    cached_status_color: Option<[u8; 3]>,
    cached_layout: Option<TextLayout>,
}

struct OverlayBuffer {
    text: Buffer,
    rect: Option<PaneRect>,
}

struct SelectorBuffer {
    text: Buffer,
    rect: Option<PaneRect>,
    selected_rect: Option<PaneRect>,
}

struct StatusBarBuffer {
    edge: StatusBarEdge,
    rect: PaneRect,
    sections: Vec<Buffer>,
    cached_text: [String; 3],
    cached_layout: Option<TextLayout>,
}

struct ConfigErrorBuffers {
    title: Buffer,
    message: Buffer,
    open_log: Buffer,
    dismiss: Buffer,
    layout: Option<ConfigErrorRenderLayout>,
}

#[derive(Clone, Copy)]
struct ConfigErrorRenderLayout {
    notice: PaneRect,
    message_top: f32,
    open_log: PaneRect,
    dismiss: PaneRect,
}

struct PaneBuffers {
    images: Vec<(toyoterm_terminal::TerminalImage, Option<graphics::GpuImage>)>,
    text: Buffer,
    cell_runs: Vec<CellRunBuffer>,
    shared_cells: HashMap<(String, u8, AttrsOwned), Arc<Buffer>>,
    cursor_glyph: Buffer,
    cursor_text: Buffer,
    has_cursor_text: bool,
    cursor_text_offset: (f32, f32),
    badge: Buffer,
    has_badge: bool,
    layout: TextLayout,
    cursor: CursorState,
    cursor_x: f32,
    rect: PaneRect,
    content_rect: PaneRect,
    active: bool,
    zoomed: bool,
    backgrounds: Vec<(PaneRect, [u8; 3])>,
    transparent_backgrounds: Vec<(PaneRect, [u8; 3], f32)>,
    selection_highlights: Vec<PaneRect>,
    selection_reverse_backgrounds: Vec<(PaneRect, [u8; 3])>,
    search_highlights: Vec<(PaneRect, bool)>,
    command_zone_markers: Vec<(PaneRect, Option<i32>)>,
    cursor_line_highlight: Option<PaneRect>,
    visual_bell: bool,
    cursor_fireworks: bool,
    colors: TerminalColors,
    cached_cells: Vec<Vec<toyoterm_terminal::TerminalCell>>,
    cached_selection: Vec<toyoterm_terminal::SelectionSpan>,
    text_cache_valid: bool,
    used_cell_runs: bool,
}

struct CellRunBuffer {
    text: Arc<Buffer>,
    column: u16,
    row: u16,
    offset_x: f32,
    offset_y: f32,
    cells: Vec<toyoterm_terminal::TerminalCell>,
}

fn terminal_colors_have_transparency(colors: &TerminalColors, default_opacity: f32) -> bool {
    colors
        .transparent_backgrounds
        .iter()
        .flatten()
        .any(|entry| entry.opacity.unwrap_or(default_opacity).clamp(0.0, 1.0) < 1.0)
}

pub(super) fn transparent_cell_fill(
    color: [u8; 3],
    opacity: f32,
    alpha_mode: CompositeAlphaMode,
    preserve_background_image: bool,
) -> [f32; 4] {
    let mut fill = rgba(color, opacity.clamp(0.0, 1.0));
    if !preserve_background_image && alpha_mode == CompositeAlphaMode::PreMultiplied {
        fill[0] *= fill[3];
        fill[1] *= fill[3];
        fill[2] *= fill[3];
    }
    fill
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct UiVertex {
    pub(super) position: [f32; 2],
    pub(super) color: [f32; 4],
}

impl UiVertex {
    pub(super) const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4],
    };
}

type ScriptFallbackCache = Box<[OnceLock<Vec<&'static str>>; 256]>;

pub(super) struct ConfiguredFallback {
    pub(super) configured: Vec<&'static str>,
    pub(super) common: Vec<&'static str>,
    pub(super) platform: PlatformFallback,
    // PlatformFallback currently distinguishes five locale groups. Keep each
    // group's per-script lists separate so the Fallback API can be queried with
    // different locales without borrowing data through a lock or leaking it.
    scripts: [OnceLock<ScriptFallbackCache>; 5],
}

impl ConfiguredFallback {
    pub(super) fn new(families: &[String]) -> Self {
        let configured = families
            .iter()
            .map(|family| intern_font_family(family))
            .collect::<Vec<_>>();
        let platform = PlatformFallback;
        let mut common = configured.clone();
        common.extend_from_slice(platform.common_fallback());
        Self {
            configured,
            common,
            platform,
            scripts: std::array::from_fn(|_| OnceLock::new()),
        }
    }
}

impl Fallback for ConfiguredFallback {
    fn common_fallback(&self) -> &[&'static str] {
        &self.common
    }

    fn forbidden_fallback(&self) -> &[&'static str] {
        self.platform.forbidden_fallback()
    }

    fn script_fallback(&self, script: Script, locale: &str) -> &[&'static str] {
        let (locale_index, locale) = platform_fallback_locale(locale);
        let scripts = self.scripts[locale_index]
            .get_or_init(|| Box::new(std::array::from_fn(|_| OnceLock::new())));
        scripts[script as usize].get_or_init(|| {
            // Configured families stay first, followed by the platform's
            // script-specific fonts. Omitting the latter makes unsupported CJK
            // characters scan and retain unrelated installed fonts.
            let mut families = self.configured.clone();
            families.extend_from_slice(self.platform.script_fallback(script, locale));
            families
        })
    }
}

fn platform_fallback_locale(locale: &str) -> (usize, &'static str) {
    let mut parts = locale.split(['-', '_']);
    match parts.next() {
        Some("ja") => (0, "ja"),
        Some("ko") => (1, "ko"),
        Some("zh") => match parts.find(|part| *part == "HK" || *part == "TW") {
            Some("HK") => (2, "zh-HK"),
            Some("TW") => (3, "zh-TW"),
            _ => (4, "en-US"),
        },
        _ => (4, "en-US"),
    }
}

pub(super) fn intern_font_family(family: &str) -> &'static str {
    static INTERNER: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let mut interner = INTERNER
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(interned) = interner.get(family) {
        return interned;
    }
    // cosmic-text's Fallback API requires family names with process lifetime.
    let interned = Box::leak(family.to_owned().into_boxed_str());
    interner.insert(family.to_owned(), interned);
    interned
}

pub(super) fn resolve_font_family(family: &str) -> Family<'_> {
    match family.to_ascii_lowercase().as_str() {
        "monospace" => Family::Monospace,
        "sans-serif" | "sans serif" => Family::SansSerif,
        "serif" => Family::Serif,
        "cursive" => Family::Cursive,
        "fantasy" => Family::Fantasy,
        _ => Family::Name(family),
    }
}

pub(super) fn resolved_font_family_name(
    database: &glyphon::fontdb::Database,
    family: &str,
    weight: u16,
) -> String {
    if resolve_font_family(family) != Family::Monospace {
        return family.to_owned();
    }
    let query = glyphon::fontdb::Query {
        families: &[Family::Monospace],
        weight: Weight(weight),
        ..Default::default()
    };
    let preferred_name = database.family_name(&Family::Monospace);
    let preferred = database
        .query(&query)
        .and_then(|id| database.face(id))
        .filter(|face| font_face_matches_weight(database, face, weight))
        .or_else(|| {
            database
                .faces()
                .filter(|face| {
                    face.families.iter().any(|(name, _)| name == preferred_name)
                        && font_face_matches_weight(database, face, weight)
                })
                .min_by_key(|face| monospace_face_order(face, weight))
        });
    let available = preferred.or_else(|| {
        // Minimal Linux installations need not have Noto Sans Mono. Preserve
        // generic monospace's choice of an installed monospaced family there.
        database
            .faces()
            .filter(|face| face.monospaced && !face.post_script_name.contains("Emoji"))
            .min_by_key(|face| monospace_face_order(face, weight))
    });
    available
        // cosmic-text's named path accepts only exact static weights or a
        // supported variable weight. Preserve generic fallback for uncommon
        // weights that only have a closest static match on this host.
        .filter(|face| font_face_matches_weight(database, face, weight))
        .and_then(|face| face.families.first())
        .map_or_else(|| family.to_owned(), |(name, _)| name.clone())
}

fn monospace_face_order(
    face: &glyphon::fontdb::FaceInfo,
    weight: u16,
) -> (u16, u16, bool, u16, u16, glyphon::fontdb::ID) {
    (
        face.weight.0.abs_diff(weight),
        face.stretch
            .to_number()
            .abs_diff(glyphon::fontdb::Stretch::Normal.to_number()),
        face.style != Style::Normal,
        face.weight.0,
        face.stretch.to_number(),
        face.id,
    )
}

fn font_face_matches_weight(
    database: &glyphon::fontdb::Database,
    face: &glyphon::fontdb::FaceInfo,
    weight: u16,
) -> bool {
    if face.weight.0 == weight {
        return true;
    }
    use glyphon::cosmic_text::skrifa::{FontRef, MetadataProvider, Tag};
    database.with_face_data(face.id, |data, index| {
        let font = FontRef::from_index(data, index).ok()?;
        let axis = font.axes().get_by_tag(Tag::new(b"wght"))?;
        let weight = f32::from(weight);
        Some(weight >= axis.min_value() && weight <= axis.max_value())
    }) == Some(Some(true))
}

pub(super) fn resolved_render_style<'a>(
    font_system: &FontSystem,
    style: &'a RenderStyle,
) -> std::borrow::Cow<'a, RenderStyle> {
    if resolve_font_family(&style.font_family) != Family::Monospace {
        return std::borrow::Cow::Borrowed(style);
    }
    let mut resolved = style.clone();
    resolved.font_family =
        resolved_font_family_name(font_system.db(), &style.font_family, style.font_weight);
    std::borrow::Cow::Owned(resolved)
}

pub(super) fn configured_font_system(fallback: &[String]) -> FontSystem {
    let locale = sys_locale::get_locale().unwrap_or_else(|| "en-US".to_owned());
    let mut database = glyphon::fontdb::Database::new();
    database.load_system_fonts();
    #[cfg(windows)]
    database.set_monospace_family("Consolas");
    #[cfg(target_os = "macos")]
    database.set_monospace_family("Menlo");
    #[cfg(not(any(windows, target_os = "macos")))]
    database.set_monospace_family("Noto Sans Mono");
    FontSystem::new_with_locale_and_db_and_fallback(
        locale,
        database,
        ConfiguredFallback::new(fallback),
    )
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct FontMemoryStats {
    pub(super) faces: usize,
    pub(super) mapped_faces: usize,
    pub(super) mapped_files: usize,
    pub(super) mapped_source_bytes: usize,
}

pub(super) fn font_memory_stats(database: &glyphon::fontdb::Database) -> FontMemoryStats {
    let mut stats = FontMemoryStats::default();
    let mut paths = HashSet::new();
    let mut sources = HashSet::new();
    for face in database.faces() {
        stats.faces += 1;
        if let glyphon::fontdb::Source::SharedFile(path, data) = &face.source {
            stats.mapped_faces += 1;
            paths.insert(path);
            // Collection faces share one source Arc. Count its bytes once;
            // separate mappings of the same path retain separate source Arcs.
            if sources.insert(Arc::as_ptr(data) as *const () as usize) {
                stats.mapped_source_bytes += data.as_ref().as_ref().len();
            }
        }
    }
    stats.mapped_files = paths.len();
    stats
}

fn trace_font_memory(font_system: &FontSystem, phase: &'static str) {
    if !tracing::enabled!(target: "toyoterm::soak", tracing::Level::TRACE) {
        return;
    }
    let stats = font_memory_stats(font_system.db());
    tracing::trace!(
        target: "toyoterm::soak",
        phase,
        font_faces = stats.faces,
        font_mapped_faces = stats.mapped_faces,
        font_mapped_files = stats.mapped_files,
        font_mapped_source_bytes = stats.mapped_source_bytes,
        "retained font file mappings (source bytes, not resident memory)"
    );
}

impl PaneBuffers {
    pub(super) fn new(
        font_system: &mut FontSystem,
        metrics: Metrics,
        layout: TextLayout,
        colors: TerminalColors,
    ) -> Self {
        let mut buffer = || {
            let mut buffer = Buffer::new(font_system, metrics);
            buffer.set_wrap(Wrap::None);
            buffer
        };
        Self {
            text: buffer(),
            cell_runs: Vec::new(),
            shared_cells: HashMap::new(),
            cursor_glyph: buffer(),
            cursor_text: buffer(),
            has_cursor_text: false,
            cursor_text_offset: (0.0, 0.0),
            badge: buffer(),
            has_badge: false,
            layout,
            cursor: CursorState {
                column: 0,
                row: 0,
                visible: false,
                shape: CursorShape::Block,
            },
            cursor_x: 0.0,
            rect: PaneRect::default(),
            content_rect: PaneRect::default(),
            active: false,
            zoomed: false,
            backgrounds: Vec::new(),
            transparent_backgrounds: Vec::new(),
            selection_highlights: Vec::new(),
            selection_reverse_backgrounds: Vec::new(),
            search_highlights: Vec::new(),
            command_zone_markers: Vec::new(),
            cursor_line_highlight: None,
            visual_bell: false,
            cursor_fireworks: false,
            colors,
            images: Vec::new(),
            cached_cells: Vec::new(),
            cached_selection: Vec::new(),
            text_cache_valid: false,
            used_cell_runs: false,
        }
    }
}

impl GpuRenderer {
    pub async fn new(window: Arc<Window>, mut style: RenderStyle) -> Result<Self, RenderError> {
        tracing::debug!(target: "toyoterm::render", "initialize GPU renderer");
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let instance = Instance::new(renderer_instance_descriptor());
        let surface = instance
            .create_surface(window.clone())
            .map_err(|error| RenderError::new("create GPU surface", error))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(|error| RenderError::new("request GPU adapter", error))?;
        let (device, queue) = adapter
            .request_device(&DeviceDescriptor {
                label: Some("toyoterm device"),
                required_limits: renderer_device_limits(),
                // DX12's default allocation policy reserves far more memory at startup.
                #[cfg(target_os = "windows")]
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            })
            .await
            .map_err(|error| RenderError::new("request GPU device", error))?;
        let device_loss = DeviceLossState::default();
        let callback_state = device_loss.clone();
        let redraw_window = window.clone();
        device.set_device_lost_callback(move |reason, message| {
            tracing::error!(
                target: "toyoterm::render",
                ?reason,
                %message,
                "GPU device lost; renderer recovery requested"
            );
            callback_state.mark_lost();
            redraw_window.request_redraw();
        });
        let capabilities = surface.get_capabilities(&adapter);
        let supported_alpha_modes = capabilities.alpha_modes.clone();
        let mut configuration = surface
            .get_default_config(&adapter, width, height)
            .ok_or_else(|| RenderError::new("configure GPU surface", "unsupported surface"))?;
        if let Some(format) = capabilities
            .formats
            .iter()
            .copied()
            .find(|format| format.is_srgb())
        {
            configuration.format = format;
        }
        configuration.alpha_mode = preferred_alpha_mode(&supported_alpha_modes, style.opacity);
        configuration.desired_maximum_frame_latency = 1;
        surface.configure(&device, &configuration);
        tracing::trace!(target: "toyoterm::perf", adapter = ?adapter.get_info(), width, height, "adapter");
        tracing::info!(
            target: "toyoterm::render",
            width,
            height,
            format = ?configuration.format,
            alpha_modes = ?supported_alpha_modes,
            alpha_mode = ?configuration.alpha_mode,
            opacity = style.opacity,
            backend = ?adapter.get_info().backend,
            adapter = %adapter.get_info().name,
            "GPU renderer initialized"
        );

        let mut font_system = configured_font_system(&style.font_fallback);
        // cosmic-text 0.19's generic monospace path probes and caches every
        // monospaced face when monospace_fallback is disabled. Resolving the
        // primary family first keeps ordinary startup text on its named path.
        style.font_family =
            resolved_font_family_name(font_system.db(), &style.font_family, style.font_weight);
        let swash_cache = SwashCache::new();
        let glyph_cache = GlyphCache::new(&device);
        let viewport = Viewport::new(&device, &glyph_cache);
        let mut text_atlas = TextAtlas::new(&device, &queue, &glyph_cache, configuration.format);
        let text_renderer = TextRenderer::new(
            &mut text_atlas,
            &device,
            wgpu::MultisampleState::default(),
            None,
        );
        let selector_text_renderer = TextRenderer::new(
            &mut text_atlas,
            &device,
            wgpu::MultisampleState::default(),
            None,
        );
        let ui_pipeline = create_ui_pipeline(&device, configuration.format);
        let inactive_window_pipeline =
            create_inactive_window_pipeline(&device, configuration.format);
        let transparent_cell_pipeline = create_ui_replace_pipeline(&device, configuration.format);
        let mut preedit = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
        preedit.set_wrap(Wrap::None);
        let mut search_text = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
        search_text.set_wrap(Wrap::None);
        let mut selector_text = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
        selector_text.set_wrap(Wrap::None);
        let mut config_error_buffer = || {
            let mut buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 18.0));
            buffer.set_wrap(Wrap::None);
            buffer
        };
        let config_error = ConfigErrorBuffers {
            title: config_error_buffer(),
            message: config_error_buffer(),
            open_log: config_error_buffer(),
            dismiss: config_error_buffer(),
            layout: None,
        };
        // Image uploads are deliberately deferred until a surface texture has
        // been acquired for the frame that will submit them.
        let background = None;
        let initial_alpha_mode = configuration.alpha_mode;
        Ok(Self {
            instance,
            window,
            surface,
            device,
            queue,
            device_loss,
            configuration,
            supported_alpha_modes,
            suspended: size.width == 0 || size.height == 0,
            clear_color: clear_color(&style, initial_alpha_mode),
            font_system,
            swash_cache,
            viewport,
            text_atlas,
            text_renderer,
            selector_text_renderer,
            ui_pipeline,
            inactive_window_pipeline,
            transparent_cell_pipeline,
            background,
            panes: HashMap::new(),
            tabs: HashMap::new(),
            workspaces: HashMap::new(),
            search: OverlayBuffer {
                text: search_text,
                rect: None,
            },
            selector: SelectorBuffer {
                text: selector_text,
                rect: None,
                selected_rect: None,
            },
            status_bars: Vec::new(),
            config_error,
            preedit,
            has_preedit: false,
            preedit_text: String::new(),
            preedit_layout: None,
            style,
        })
    }

    pub fn set_style(&mut self, mut style: RenderStyle) {
        let same_image = match (&self.style.background_image, &style.background_image) {
            (Some(old), Some(new)) => {
                old.width == new.width
                    && old.height == new.height
                    && Arc::ptr_eq(&old.pixels, &new.pixels)
            }
            (None, None) => true,
            _ => false,
        };
        if !same_image {
            // Do not upload here: style updates may arrive while the surface is
            // occluded. The next acquired frame creates and submits the image.
            self.background = None;
        }
        if self.style.font_fallback != style.font_fallback {
            self.reset_font_system(&style.font_fallback);
        }
        style.font_family =
            resolved_font_family_name(self.font_system.db(), &style.font_family, style.font_weight);
        let has_transparent_cells = self
            .panes
            .values()
            .any(|pane| terminal_colors_have_transparency(&pane.colors, style.opacity));
        let alpha_mode = preferred_alpha_mode_for_content(
            &self.supported_alpha_modes,
            style.opacity,
            has_transparent_cells,
        );
        let alpha_mode_changed = self.configuration.alpha_mode != alpha_mode;
        self.configuration.alpha_mode = alpha_mode;
        self.clear_color = clear_color(&style, alpha_mode);
        self.style = style;
        // Font family and weight are part of every terminal text buffer. Style
        // changes are rare, so invalidate here instead of burdening the hot
        // update path with another cache key.
        for pane in self.panes.values_mut() {
            pane.text_cache_valid = false;
            pane.shared_cells.clear();
            for run in &mut pane.cell_runs {
                run.cells.clear();
            }
        }
        for tab in self.tabs.values_mut().chain(self.workspaces.values_mut()) {
            tab.cached_layout = None;
        }
        for status in &mut self.status_bars {
            status.cached_layout = None;
        }
        self.preedit_layout = None;
        if alpha_mode_changed && !self.suspended {
            self.surface.configure(&self.device, &self.configuration);
        }
        tracing::debug!(
            target: "toyoterm::render",
            alpha_mode = ?self.configuration.alpha_mode,
            opacity = self.style.opacity,
            "renderer style updated"
        );
    }

    /// Returns the logical advance of one cell for the active terminal font.
    ///
    /// Cell geometry must come from the resolved font rather than a platform-
    /// independent constant: the generic `monospace` family resolves to fonts
    /// with different advances on Windows, macOS, and Linux.
    pub fn terminal_cell_width(&mut self, font_size: f32) -> f32 {
        let width = measure_cell_width(
            &mut self.font_system,
            &self.style.font_family,
            self.style.font_weight,
            font_size,
        );
        trace_font_memory(&self.font_system, "cell_width");
        width
    }

    fn reset_font_system(&mut self, fallback: &[String]) {
        self.font_system = configured_font_system(fallback);
        self.panes.clear();
        self.tabs.clear();
        self.workspaces.clear();

        let mut preedit = Buffer::new(&mut self.font_system, Metrics::new(14.0, 18.0));
        preedit.set_wrap(Wrap::None);
        self.preedit = preedit;
        self.has_preedit = false;
        self.preedit_text.clear();
        self.preedit_layout = None;

        let mut search_text = Buffer::new(&mut self.font_system, Metrics::new(14.0, 18.0));
        search_text.set_wrap(Wrap::None);
        self.search = OverlayBuffer {
            text: search_text,
            rect: None,
        };
        let mut selector_text = Buffer::new(&mut self.font_system, Metrics::new(14.0, 18.0));
        selector_text.set_wrap(Wrap::None);
        self.selector = SelectorBuffer {
            text: selector_text,
            rect: None,
            selected_rect: None,
        };
        self.status_bars.clear();

        let mut buffer = || {
            let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(14.0, 18.0));
            buffer.set_wrap(Wrap::None);
            buffer
        };
        self.config_error = ConfigErrorBuffers {
            title: buffer(),
            message: buffer(),
            open_log: buffer(),
            dismiss: buffer(),
            layout: None,
        };
    }

    pub fn update_panes(&mut self, panes: &[PaneRenderData<'_>], layout: TextLayout) {
        let _update = performance::Stage::new("pane_update_shaping");
        let has_transparent_cells = panes
            .iter()
            .any(|pane| terminal_colors_have_transparency(&pane.colors, self.style.opacity));
        let alpha_mode = preferred_alpha_mode_for_content(
            &self.supported_alpha_modes,
            self.style.opacity,
            has_transparent_cells,
        );
        if self.configuration.alpha_mode != alpha_mode {
            self.configuration.alpha_mode = alpha_mode;
            self.clear_color = clear_color(&self.style, alpha_mode);
            if !self.suspended {
                self.surface.configure(&self.device, &self.configuration);
            }
        }
        let active_panes = panes.iter().map(|pane| pane.pane).collect::<HashSet<_>>();
        self.panes.retain(|pane, _| active_panes.contains(pane));
        let metrics = Metrics::new(layout.font_size.max(1.0), layout.line_height.max(1.0));
        let font_family = self.style.font_family.clone();
        let font_weight = self.style.font_weight;
        for pane in panes {
            let background = pane.colors.background;
            let use_cell_runs = pane
                .snapshot
                .cells
                .iter()
                .flatten()
                .any(|cell| !cell.text.is_ascii());
            if !self.panes.contains_key(&pane.pane) {
                self.panes.insert(
                    pane.pane,
                    PaneBuffers::new(&mut self.font_system, metrics, layout, pane.colors),
                );
            }
            let buffers = self
                .panes
                .get_mut(&pane.pane)
                .expect("pane buffers were inserted");
            let text_cache_matches = buffers.text_cache_valid
                && buffers.used_cell_runs == use_cell_runs
                && buffers.layout == layout
                && buffers.rect == pane.rect
                && buffers.colors == pane.colors
                && buffers.cached_selection == pane.snapshot.selection
                && (use_cell_runs
                    || (buffers.cursor.column == pane.cursor.column
                        && buffers.cursor.row == pane.cursor.row));
            buffers.layout = layout;
            let mut cached = std::mem::take(&mut buffers.images);
            for image in &pane.snapshot.images {
                if image.width > self.device.limits().max_texture_dimension_2d
                    || image.height > self.device.limits().max_texture_dimension_2d
                {
                    continue;
                }
                let gpu = if let Some(index) = cached.iter().position(|(previous, _)| {
                    previous.id == image.id && Arc::ptr_eq(&previous.rgba, &image.rgba)
                }) {
                    cached.swap_remove(index).1
                } else {
                    // Defer the texture upload until render has acquired a
                    // SurfaceTexture that can consume the queue write.
                    None
                };
                buffers.images.push((image.clone(), gpu));
            }
            let cursor_block = cursor_text_block(pane.snapshot, pane.cursor);
            buffers.cursor = if let Some((row, cell)) = cursor_block {
                CursorState {
                    column: cell.column,
                    row,
                    ..pane.cursor
                }
            } else {
                pane.cursor
            };
            buffers.rect = pane.rect;
            let content_left = (pane.rect.x as f32 + layout.horizontal_padding)
                .floor()
                .max(0.0) as u32;
            let content_top = (pane.rect.y as f32 + layout.vertical_padding)
                .floor()
                .max(0.0) as u32;
            let content_right = (pane.rect.x as f32
                + layout.horizontal_padding
                + f32::from(pane.snapshot.columns) * layout.cell_width)
                .ceil()
                .max(0.0) as u32;
            let content_bottom = (pane.rect.y as f32
                + layout.vertical_padding
                + f32::from(pane.snapshot.rows) * layout.line_height)
                .ceil()
                .max(0.0) as u32;
            let pane_right = pane.rect.x.saturating_add(pane.rect.width);
            let pane_bottom = pane.rect.y.saturating_add(pane.rect.height);
            buffers.content_rect = PaneRect::new(
                content_left.min(pane_right),
                content_top.min(pane_bottom),
                content_right.min(pane_right).saturating_sub(content_left),
                content_bottom.min(pane_bottom).saturating_sub(content_top),
            );
            buffers.active = pane.active;
            buffers.zoomed = pane.zoomed;
            buffers.colors = pane.colors;
            buffers.backgrounds = terminal_backgrounds(
                pane.snapshot,
                pane.rect,
                layout,
                &pane.colors,
                self.style.background_image.is_some(),
                background != self.style.background
                    && terminal_colors_have_transparency(&pane.colors, self.style.opacity),
                self.style.opacity,
            );
            buffers.transparent_backgrounds = terminal_transparent_backgrounds(
                pane.snapshot,
                pane.rect,
                layout,
                &pane.colors,
                self.style.opacity,
            );
            if pane.colors.selection_background_dynamic {
                buffers.selection_highlights.clear();
                buffers.selection_reverse_backgrounds =
                    selection_reverse_backgrounds(pane.snapshot, pane.rect, layout, &pane.colors);
            } else {
                buffers.selection_highlights =
                    selection_highlight_rects(pane.snapshot, pane.rect, layout);
                buffers.selection_reverse_backgrounds.clear();
            }
            buffers.search_highlights = search_highlight_rects(pane.snapshot, pane.rect, layout);
            buffers.command_zone_markers =
                command_zone_marker_rects(pane.snapshot, pane.rect, layout);
            buffers.cursor_line_highlight = if pane.cursor_line_highlight {
                cursor_line_highlight_rect(pane.rect, layout, pane.cursor.row)
            } else {
                None
            };
            buffers.visual_bell = pane.visual_bell;
            buffers.cursor_fireworks = pane.cursor_fireworks;
            if !use_cell_runs
                && !(text_cache_matches && buffers.cached_cells == pane.snapshot.cells)
            {
                let default_attrs = Attrs::new()
                    .family(resolve_font_family(&font_family))
                    .weight(Weight(font_weight));
                let rich_text = terminal_rich_text(
                    pane.snapshot,
                    Some(pane.cursor),
                    &font_family,
                    font_weight,
                    &pane.colors,
                );
                let content_width = pane
                    .rect
                    .width
                    .saturating_sub((layout.horizontal_padding * 2.0) as u32)
                    as f32;
                let content_height = pane
                    .rect
                    .height
                    .saturating_sub((layout.vertical_padding * 2.0) as u32)
                    as f32;
                // A terminal is a fixed grid even when the selected font (or a
                // platform-specific fallback) reports a different advance.  In
                // particular, Windows' generic monospace resolution and DPI
                // scaling can otherwise accumulate enough fractional advance to
                // visibly break columnar output such as `ls` and move the cursor
                // away from its logical cell.
                buffers.text.set_monospace_width(Some(layout.cell_width));
                buffers.text.set_metrics_and_size(
                    metrics,
                    Some(content_width),
                    Some(content_height),
                );
                if rich_text.is_empty() {
                    buffers.text.set_text(
                        &pane.snapshot.lines.join("\n"),
                        &default_attrs,
                        Shaping::Advanced,
                        None,
                    );
                } else {
                    buffers.text.set_rich_text(
                        rich_text
                            .iter()
                            .map(|(text, attrs)| (text.as_str(), attrs.clone())),
                        &default_attrs,
                        Shaping::Advanced,
                        None,
                    );
                }
                {
                    let _shaping = performance::Stage::new("glyph_shaping");
                    buffers
                        .text
                        .shape_until_scroll(&mut self.font_system, false);
                }
                buffers.cached_cells.clone_from(&pane.snapshot.cells);
            }
            buffers.cursor_x = pane_cursor_x(buffers.cursor, layout.cell_width);

            let cell_runs = if use_cell_runs {
                terminal_cell_runs(pane.snapshot)
            } else {
                Vec::new()
            };
            if !text_cache_matches {
                buffers.shared_cells.clear();
            }
            buffers.cell_runs.truncate(cell_runs.len());
            for (index, (row, cells)) in cell_runs.into_iter().enumerate() {
                if index == buffers.cell_runs.len() {
                    let mut text = Buffer::new(&mut self.font_system, metrics);
                    text.set_wrap(Wrap::None);
                    buffers.cell_runs.push(CellRunBuffer {
                        text: Arc::new(text),
                        column: 0,
                        row: 0,
                        offset_x: 0.0,
                        offset_y: 0.0,
                        cells: Vec::new(),
                    });
                }
                let run = &mut buffers.cell_runs[index];
                let column = cells[0].column;
                let context = CellRenderContext {
                    row,
                    selection: &pane.snapshot.selection,
                    colors: &pane.colors,
                };
                let shared_key = shared_cell_key(cells, &self.style, &context);
                if let Some(shared) = shared_key
                    .as_ref()
                    .and_then(|key| buffers.shared_cells.get(key))
                {
                    run.text = Arc::clone(shared);
                    run.column = column;
                    run.row = row;
                    (run.offset_x, run.offset_y) = sized_text_offsets(&cells[0], layout);
                    run.cells.clear();
                    run.cells.extend_from_slice(cells);
                    continue;
                }
                if !cell_run_cache_matches(
                    text_cache_matches,
                    run.column,
                    run.row,
                    &run.cells,
                    row,
                    cells,
                ) {
                    run.column = column;
                    run.row = row;
                    (run.offset_x, run.offset_y) = sized_text_offsets(&cells[0], layout);
                    if Arc::get_mut(&mut run.text).is_none() {
                        run.text = Arc::new(Buffer::new(&mut self.font_system, metrics));
                    }
                    update_terminal_cell_buffer(
                        Arc::get_mut(&mut run.text).expect("cell buffer is uniquely owned"),
                        &mut self.font_system,
                        cells,
                        layout,
                        &self.style,
                        context,
                    );
                    run.cells.clear();
                    run.cells.extend_from_slice(cells);
                }
                // Bound retained shaping data independently of scrollback or the
                // number of distinct glyphs printed over the pane's lifetime.
                if let Some(key) = shared_key
                    && buffers.shared_cells.len() < 512
                {
                    buffers.shared_cells.insert(key, Arc::clone(&run.text));
                }
            }

            buffers
                .cached_selection
                .clone_from(&pane.snapshot.selection);
            buffers.text_cache_valid = true;
            buffers.used_cell_runs = use_cell_runs;

            let cursor_columns = cursor_block
                .map(|(_, cell)| cell)
                .or_else(|| cursor_cell(pane.snapshot, pane.cursor))
                .map_or(1, |cell| usize::from(cell.width).max(1));
            let cursor_rows = cursor_block.map_or(1, |(_, cell)| {
                usize::from(cell.text_size.expect("sized cursor block").rows)
            });
            let cursor_glyph = cursor_glyph(pane.cursor.shape, cursor_columns, cursor_rows);
            buffers
                .cursor_glyph
                .set_monospace_width(Some(layout.cell_width));
            buffers.cursor_glyph.set_metrics_and_size(
                metrics,
                cursor_block.map(|(_, cell)| f32::from(cell.width) * layout.cell_width),
                cursor_block.map(|(_, cell)| {
                    f32::from(cell.text_size.expect("sized cursor block").rows) * layout.line_height
                }),
            );
            buffers.cursor_glyph.set_text(
                &cursor_glyph,
                &Attrs::new()
                    .family(resolve_font_family(&self.style.font_family))
                    .weight(Weight(self.style.font_weight)),
                Shaping::Advanced,
                None,
            );
            buffers
                .cursor_glyph
                .shape_until_scroll(&mut self.font_system, false);
            buffers.has_cursor_text = false;
            if let Some(cell) = cursor_text_cell(pane.snapshot, pane.cursor) {
                update_cursor_text_buffer(
                    &mut buffers.cursor_text,
                    &mut self.font_system,
                    cell,
                    layout,
                    &self.style,
                    &pane.colors,
                );
                buffers.cursor_text_offset = sized_text_offsets(cell, layout);
                buffers.has_cursor_text = true;
            }

            buffers.has_badge = pane.badge.is_some_and(|badge| !badge.is_empty());
            buffers.badge.set_metrics_and_size(
                Metrics::new(
                    (layout.font_size * 0.85).max(1.0),
                    layout.line_height.max(1.0),
                ),
                Some(
                    pane.rect
                        .width
                        .saturating_sub((layout.horizontal_padding * 2.0) as u32)
                        as f32,
                ),
                Some(layout.line_height),
            );
            buffers.badge.set_text(
                pane.badge.unwrap_or_default(),
                &Attrs::new()
                    .family(resolve_font_family(&self.style.font_family))
                    .weight(Weight::SEMIBOLD),
                Shaping::Advanced,
                None,
            );
            if let Some(line) = buffers.badge.lines.first_mut() {
                line.set_align(Some(Align::Right));
            }
            buffers
                .badge
                .shape_until_scroll(&mut self.font_system, false);
        }
        trace_font_memory(&self.font_system, "pane_update");
    }

    pub fn update_tabs(&mut self, tabs: &[TabRenderData<'_>], layout: TextLayout) {
        tracing::trace!(
            target: "toyoterm::soak",
            renderer_cached_panes = self.panes.len(),
            renderer_images = self.panes.values().map(|pane| pane.images.len()).sum::<usize>(),
            renderer_textures = self.panes.values().flat_map(|pane| &pane.images)
                .filter(|(_, gpu)| gpu.is_some()).count(),
            "renderer resources after pane update (textures uploaded on render)"
        );
        let active_tabs = tabs.iter().map(|tab| tab.tab).collect::<HashSet<_>>();
        self.tabs.retain(|tab, _| active_tabs.contains(tab));
        let metrics = Metrics::new(layout.font_size.max(1.0), layout.line_height.max(1.0));
        for tab in tabs {
            if !self.tabs.contains_key(&tab.tab) {
                let mut text = Buffer::new(&mut self.font_system, metrics);
                text.set_wrap(Wrap::None);
                self.tabs.insert(
                    tab.tab,
                    TabBuffer {
                        text,
                        rect: tab.rect,
                        active: tab.active,
                        background: tab.background,
                        indicator: tab.indicator,
                        cached_title: String::new(),
                        cached_status: None,
                        cached_status_color: None,
                        cached_layout: None,
                    },
                );
            }
            let buffer = self
                .tabs
                .get_mut(&tab.tab)
                .expect("tab buffer was inserted");
            let text_unchanged = buffer.cached_layout == Some(layout)
                && buffer.rect == tab.rect
                && buffer.indicator.is_some() == tab.indicator.is_some()
                && buffer.cached_title == tab.title
                && buffer.cached_status.as_deref() == tab.status
                && buffer.cached_status_color == tab.status_color;
            buffer.rect = tab.rect;
            buffer.active = tab.active;
            buffer.background = tab.background;
            buffer.indicator = tab.indicator;
            if text_unchanged {
                continue;
            }
            let text_inset = if tab.indicator.is_some() { 28 } else { 16 };
            buffer.text.set_metrics_and_size(
                metrics,
                Some(tab.rect.width.saturating_sub(text_inset) as f32),
                Some(tab.rect.height as f32),
            );
            let default_attrs = Attrs::new()
                .family(resolve_font_family(&self.style.font_family))
                .weight(Weight(self.style.font_weight));
            if let Some(status) = tab.status {
                let status_attrs = tab.status_color.map_or_else(
                    || default_attrs.clone(),
                    |color| default_attrs.clone().color(glyph_color(color, 255)),
                );
                buffer.text.set_rich_text(
                    [
                        (tab.title, default_attrs.clone()),
                        (" · ", default_attrs.clone()),
                        (status, status_attrs),
                    ],
                    &default_attrs,
                    Shaping::Advanced,
                    None,
                );
            } else {
                buffer
                    .text
                    .set_text(tab.title, &default_attrs, Shaping::Advanced, None);
            }
            buffer.text.shape_until_scroll(&mut self.font_system, false);
            buffer.cached_title.clear();
            buffer.cached_title.push_str(tab.title);
            buffer.cached_status = tab.status.map(str::to_owned);
            buffer.cached_status_color = tab.status_color;
            buffer.cached_layout = Some(layout);
        }
    }

    pub fn update_workspaces(
        &mut self,
        workspaces: &[WorkspaceRenderData<'_>],
        layout: TextLayout,
    ) {
        let active_workspaces = workspaces
            .iter()
            .map(|workspace| workspace.workspace)
            .collect::<HashSet<_>>();
        self.workspaces
            .retain(|workspace, _| active_workspaces.contains(workspace));
        let metrics = Metrics::new(
            (layout.font_size * 0.85).max(1.0),
            (layout.line_height * 0.85).max(1.0),
        );
        for workspace in workspaces {
            if !self.workspaces.contains_key(&workspace.workspace) {
                let mut text = Buffer::new(&mut self.font_system, metrics);
                text.set_wrap(Wrap::None);
                self.workspaces.insert(
                    workspace.workspace,
                    TabBuffer {
                        text,
                        rect: workspace.rect,
                        active: workspace.active,
                        background: None,
                        indicator: None,
                        cached_title: String::new(),
                        cached_status: None,
                        cached_status_color: None,
                        cached_layout: None,
                    },
                );
            }
            let buffer = self
                .workspaces
                .get_mut(&workspace.workspace)
                .expect("workspace buffer was inserted");
            let text_unchanged = buffer.cached_layout == Some(layout)
                && buffer.rect == workspace.rect
                && buffer.cached_title == workspace.name;
            buffer.rect = workspace.rect;
            buffer.active = workspace.active;
            buffer.background = None;
            if text_unchanged {
                continue;
            }
            buffer.text.set_metrics_and_size(
                metrics,
                Some(workspace.rect.width.saturating_sub(12) as f32),
                Some(workspace.rect.height as f32),
            );
            buffer.text.set_text(
                workspace.name,
                &Attrs::new()
                    .family(resolve_font_family(&self.style.font_family))
                    .weight(Weight(self.style.font_weight)),
                Shaping::Advanced,
                None,
            );
            buffer.text.shape_until_scroll(&mut self.font_system, false);
            buffer.cached_title.clear();
            buffer.cached_title.push_str(workspace.name);
            buffer.cached_status = None;
            buffer.cached_status_color = None;
            buffer.cached_layout = Some(layout);
        }
    }

    pub fn update_search(&mut self, search: Option<SearchRenderData<'_>>, layout: TextLayout) {
        let Some(search) = search else {
            self.search.rect = None;
            return;
        };
        self.search.rect = Some(search.rect);
        let metrics = Metrics::new(layout.font_size.max(1.0), layout.line_height.max(1.0));
        self.search.text.set_metrics_and_size(
            metrics,
            Some(search.rect.width.saturating_sub(24) as f32),
            Some(search.rect.height.saturating_sub(16) as f32),
        );
        self.search.text.set_text(
            search.text,
            &Attrs::new()
                .family(resolve_font_family(&self.style.font_family))
                .weight(Weight(self.style.font_weight)),
            Shaping::Advanced,
            None,
        );
        self.search
            .text
            .shape_until_scroll(&mut self.font_system, false);
    }

    pub fn update_selector(
        &mut self,
        selector: Option<SelectorRenderData<'_>>,
        layout: TextLayout,
    ) {
        let Some(selector) = selector else {
            self.selector.rect = None;
            self.selector.selected_rect = None;
            return;
        };
        self.selector.rect = Some(selector.rect);
        self.selector.selected_rect = selector.selected_rect;
        let metrics = Metrics::new(layout.font_size.max(1.0), layout.line_height.max(1.0));
        self.selector.text.set_metrics_and_size(
            metrics,
            Some(selector.rect.width.saturating_sub(32) as f32),
            Some(selector.rect.height.saturating_sub(24) as f32),
        );
        self.selector.text.set_text(
            selector.text,
            &Attrs::new()
                .family(resolve_font_family(&self.style.font_family))
                .weight(Weight(self.style.font_weight)),
            Shaping::Advanced,
            None,
        );
        self.selector
            .text
            .shape_until_scroll(&mut self.font_system, false);
    }

    pub fn update_status_bars(&mut self, statuses: &[StatusBarRenderData<'_>], layout: TextLayout) {
        let metrics = Metrics::new(
            (layout.font_size * 0.85).max(1.0),
            (layout.line_height * 0.85).max(1.0),
        );
        while self.status_bars.len() < statuses.len() {
            let mut sections = Vec::with_capacity(3);
            for _ in 0..3 {
                let mut text = Buffer::new(&mut self.font_system, metrics);
                text.set_wrap(Wrap::None);
                sections.push(text);
            }
            self.status_bars.push(StatusBarBuffer {
                edge: StatusBarEdge::Bottom,
                rect: PaneRect::default(),
                sections,
                cached_text: Default::default(),
                cached_layout: None,
            });
        }
        self.status_bars.truncate(statuses.len());
        for (buffer, status) in self.status_bars.iter_mut().zip(statuses) {
            let layout_unchanged =
                buffer.cached_layout == Some(layout) && buffer.rect == status.rect;
            buffer.edge = status.edge;
            buffer.rect = status.rect;
            for (index, alignment) in [
                StatusBarAlignment::Left,
                StatusBarAlignment::Center,
                StatusBarAlignment::Right,
            ]
            .into_iter()
            .enumerate()
            {
                let text = status_bar_section_text(status.items, alignment);
                if layout_unchanged && buffer.cached_text[index] == text {
                    continue;
                }
                let section = &mut buffer.sections[index];
                section.set_metrics_and_size(
                    metrics,
                    Some(status.rect.width.saturating_sub(16) as f32),
                    Some(status.rect.height as f32),
                );
                section.set_text(
                    &text,
                    &Attrs::new()
                        .family(resolve_font_family(&self.style.font_family))
                        .weight(Weight(self.style.font_weight)),
                    Shaping::Advanced,
                    None,
                );
                if let Some(line) = section.lines.first_mut() {
                    line.set_align(Some(match alignment {
                        StatusBarAlignment::Left => Align::Left,
                        StatusBarAlignment::Center => Align::Center,
                        StatusBarAlignment::Right => Align::Right,
                    }));
                }
                section.shape_until_scroll(&mut self.font_system, false);
                buffer.cached_text[index] = text;
            }
            buffer.cached_layout = Some(layout);
        }
    }

    pub fn update_config_error(
        &mut self,
        error: Option<ConfigErrorRenderData<'_>>,
        layout: TextLayout,
    ) {
        let Some(error) = error else {
            self.config_error.layout = None;
            return;
        };
        self.config_error.layout = Some(ConfigErrorRenderLayout {
            notice: error.notice_rect,
            message_top: error.notice_rect.y as f32 + layout.line_height + 4.0,
            open_log: error.open_log_rect,
            dismiss: error.dismiss_rect,
        });
        let metrics = Metrics::new(layout.font_size.max(1.0), layout.line_height.max(1.0));
        let attrs = Attrs::new()
            .family(resolve_font_family(&self.style.font_family))
            .weight(Weight(self.style.font_weight));

        self.config_error.title.set_metrics_and_size(
            metrics,
            Some(error.notice_rect.width.saturating_sub(16) as f32),
            Some(layout.line_height),
        );
        self.config_error.title.set_text(
            "Toyoterm Ruby Error",
            &attrs.clone().weight(Weight(700)),
            Shaping::Advanced,
            None,
        );
        self.config_error
            .title
            .shape_until_scroll(&mut self.font_system, false);

        let message_height = error
            .notice_rect
            .height
            .saturating_sub(error.open_log_rect.height)
            .saturating_sub(layout.line_height as u32);
        self.config_error.message.set_metrics_and_size(
            metrics,
            Some(error.notice_rect.width.saturating_sub(16) as f32),
            Some(message_height as f32),
        );
        self.config_error
            .message
            .set_text(error.message, &attrs, Shaping::Advanced, None);
        self.config_error
            .message
            .shape_until_scroll(&mut self.font_system, false);

        for (buffer, rect, text) in [
            (
                &mut self.config_error.open_log,
                error.open_log_rect,
                if error.log_expanded {
                    "Hide Log"
                } else {
                    "Open Log"
                },
            ),
            (
                &mut self.config_error.dismiss,
                error.dismiss_rect,
                "Dismiss",
            ),
        ] {
            buffer.set_metrics_and_size(
                metrics,
                Some(rect.width.saturating_sub(16) as f32),
                Some(rect.height as f32),
            );
            buffer.set_text(text, &attrs, Shaping::Advanced, None);
            buffer.shape_until_scroll(&mut self.font_system, false);
        }
    }

    pub fn update_preedit(&mut self, text: Option<&str>, layout: TextLayout) {
        let text = text.unwrap_or_default();
        self.has_preedit = !text.is_empty();
        if self.preedit_layout == Some(layout) && self.preedit_text == text {
            return;
        }
        let metrics = Metrics::new(layout.font_size.max(1.0), layout.line_height.max(1.0));
        self.preedit.set_metrics_and_size(metrics, None, None);
        self.preedit.set_text(
            text,
            &Attrs::new()
                .family(resolve_font_family(&self.style.font_family))
                .weight(Weight(self.style.font_weight)),
            Shaping::Advanced,
            None,
        );
        self.preedit
            .shape_until_scroll(&mut self.font_system, false);
        self.preedit_text.clear();
        self.preedit_text.push_str(text);
        self.preedit_layout = Some(layout);
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        match surface_resize(size) {
            SurfaceResize::Suspend => {
                self.suspended = true;
            }
            SurfaceResize::Configure { width, height } => {
                self.suspended = false;
                self.configuration.width = width;
                self.configuration.height = height;
                self.surface.configure(&self.device, &self.configuration);
            }
        }
    }

    pub fn size(&self) -> PhysicalSize<u32> {
        PhysicalSize::new(self.configuration.width, self.configuration.height)
    }

    pub fn render(&mut self) -> Result<RenderOutcome, RenderError> {
        let _render = performance::Stage::new("gpu_frame");
        if self.device_loss.take_lost() {
            return Ok(RenderOutcome::DeviceLost);
        }
        if self.suspended {
            return Ok(RenderOutcome::Skipped);
        }

        let start = surface_frame_start(self.surface.get_current_texture());
        match after_surface_acquisition(start, |frame| self.render_acquired_frame(frame)) {
            Ok(result) => result,
            Err(SurfaceRecoveryAction::Skip) => Ok(RenderOutcome::Skipped),
            Err(SurfaceRecoveryAction::Reconfigure) => {
                self.surface.configure(&self.device, &self.configuration);
                Ok(RenderOutcome::Skipped)
            }
            Err(SurfaceRecoveryAction::Recreate) => {
                self.recreate_surface()?;
                Ok(RenderOutcome::Skipped)
            }
            Err(SurfaceRecoveryAction::Fail) => Err(RenderError::new(
                "acquire GPU frame",
                "surface validation failed",
            )),
        }
    }

    fn render_acquired_frame(
        &mut self,
        acquired: AcquiredFrame<wgpu::SurfaceTexture>,
    ) -> Result<RenderOutcome, RenderError> {
        let AcquiredFrame {
            texture: frame,
            suboptimal,
        } = acquired;

        let upload_timer = performance::Stage::new("image_upload");
        let mut uploaded_images = 0_u64;
        let mut retained_images = 0_u64;
        if self.background.is_none()
            && let Some(image) = self.style.background_image.as_ref()
        {
            self.background = Some(background::GpuBackground::new(
                &self.device,
                &self.queue,
                self.configuration.format,
                image,
            )?);
        }
        for pane in self.panes.values_mut() {
            for (image, gpu) in &mut pane.images {
                retained_images += 1;
                if gpu.is_none() {
                    uploaded_images += 1;
                    *gpu = Some(graphics::GpuImage::new(
                        &self.device,
                        &self.queue,
                        self.configuration.format,
                        image,
                    ));
                }
            }
        }

        drop(upload_timer);
        if tracing::enabled!(target: "toyoterm::perf", tracing::Level::TRACE) {
            let ts_ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            tracing::trace!(target: "toyoterm::perf", uploaded_images, retained_images, ts_ns, "image_cache");
        }
        self.viewport.update(
            &self.queue,
            Resolution {
                width: self.configuration.width,
                height: self.configuration.height,
            },
        );
        let mut text_areas =
            Vec::with_capacity(self.panes.len() * 3 + self.tabs.len() + self.workspaces.len() + 7);
        for workspace in self.workspaces.values() {
            text_areas.push(TextArea {
                buffer: &workspace.text,
                left: workspace.rect.x as f32 + 6.0,
                top: workspace.rect.y as f32 + 2.0,
                scale: 1.0,
                bounds: pane_bounds(workspace.rect),
                default_color: if workspace.active {
                    glyph_color(self.style.cursor, 255)
                } else {
                    glyph_color(self.style.foreground, 140)
                },
                custom_glyphs: &[],
            });
        }
        for tab in self.tabs.values() {
            text_areas.push(TextArea {
                buffer: &tab.text,
                left: tab.rect.x as f32 + if tab.indicator.is_some() { 20.0 } else { 8.0 },
                top: tab.rect.y as f32 + 4.0,
                scale: 1.0,
                bounds: pane_bounds(tab.rect),
                default_color: if tab.active {
                    glyph_color(self.style.cursor, 255)
                } else {
                    glyph_color(self.style.foreground, 170)
                },
                custom_glyphs: &[],
            });
        }
        if let Some(rect) = self.search.rect {
            text_areas.push(TextArea {
                buffer: &self.search.text,
                left: rect.x as f32 + 12.0,
                top: rect.y as f32 + 8.0,
                scale: 1.0,
                bounds: pane_bounds(rect),
                default_color: glyph_color(self.style.cursor, 255),
                custom_glyphs: &[],
            });
        }
        for status_bar in &self.status_bars {
            for section in &status_bar.sections {
                text_areas.push(TextArea {
                    buffer: section,
                    left: status_bar.rect.x as f32 + 8.0,
                    top: status_bar.rect.y as f32 + 2.0,
                    scale: 1.0,
                    bounds: pane_bounds(status_bar.rect),
                    default_color: glyph_color(self.style.foreground, 190),
                    custom_glyphs: &[],
                });
            }
        }
        if let Some(layout) = self.config_error.layout {
            text_areas.push(TextArea {
                buffer: &self.config_error.title,
                left: layout.notice.x as f32 + 8.0,
                top: layout.notice.y as f32 + 4.0,
                scale: 1.0,
                bounds: pane_bounds(layout.notice),
                default_color: glyph_color([255, 120, 110], 255),
                custom_glyphs: &[],
            });
            text_areas.push(TextArea {
                buffer: &self.config_error.message,
                left: layout.notice.x as f32 + 8.0,
                top: layout.message_top,
                scale: 1.0,
                bounds: pane_bounds(layout.notice),
                default_color: glyph_color(self.style.foreground, 255),
                custom_glyphs: &[],
            });
            for (buffer, rect) in [
                (&self.config_error.open_log, layout.open_log),
                (&self.config_error.dismiss, layout.dismiss),
            ] {
                text_areas.push(TextArea {
                    buffer,
                    left: rect.x as f32 + 8.0,
                    top: rect.y as f32 + 4.0,
                    scale: 1.0,
                    bounds: pane_bounds(rect),
                    default_color: glyph_color(self.style.cursor, 255),
                    custom_glyphs: &[],
                });
            }
        }
        for pane in self.panes.values() {
            let placement = pane_text_placement(pane.rect, pane.layout, pane.cursor, pane.cursor_x);
            let bounds = pane_bounds(placement.bounds);
            if pane.cell_runs.is_empty() {
                text_areas.push(TextArea {
                    buffer: &pane.text,
                    left: placement.text_left,
                    top: placement.text_top,
                    scale: 1.0,
                    bounds,
                    default_color: glyph_color(pane.colors.foreground, 255),
                    custom_glyphs: &[],
                });
            } else {
                for run in &pane.cell_runs {
                    text_areas.push(TextArea {
                        buffer: &run.text,
                        left: placement.text_left
                            + f32::from(run.column) * pane.layout.cell_width
                            + run.offset_x,
                        top: placement.text_top
                            + f32::from(run.row) * pane.layout.line_height
                            + run.offset_y,
                        scale: 1.0,
                        bounds,
                        default_color: glyph_color(pane.colors.foreground, 255),
                        custom_glyphs: &[],
                    });
                }
            }
            if pane.active && pane.cursor.visible {
                text_areas.push(TextArea {
                    buffer: &pane.cursor_glyph,
                    left: placement.cursor_left,
                    top: placement.cursor_top,
                    scale: 1.0,
                    bounds,
                    default_color: glyph_color(pane.colors.cursor, 255),
                    custom_glyphs: &[],
                });
                if pane.has_cursor_text {
                    text_areas.push(TextArea {
                        buffer: &pane.cursor_text,
                        left: placement.cursor_left + pane.cursor_text_offset.0,
                        top: placement.cursor_top + pane.cursor_text_offset.1,
                        scale: 1.0,
                        bounds,
                        default_color: glyph_color(cursor_text_color(&pane.colors), 255),
                        custom_glyphs: &[],
                    });
                }
            }
            if pane.active && self.has_preedit && self.selector.rect.is_none() {
                text_areas.push(TextArea {
                    buffer: &self.preedit,
                    left: placement.cursor_left,
                    top: placement.cursor_top,
                    scale: 1.0,
                    bounds,
                    default_color: glyph_color(self.style.cursor, 255),
                    custom_glyphs: &[],
                });
            }
            if pane.has_badge {
                text_areas.push(TextArea {
                    buffer: &pane.badge,
                    left: pane.rect.x as f32 + pane.layout.horizontal_padding,
                    top: pane.rect.y as f32 + pane.layout.vertical_padding,
                    scale: 1.0,
                    bounds: pane_bounds(pane.rect),
                    default_color: glyph_color(self.style.cursor, 255),
                    custom_glyphs: &[],
                });
            }
        }
        self.text_renderer
            .prepare(
                &self.device,
                &self.queue,
                &mut self.font_system,
                &mut self.text_atlas,
                &self.viewport,
                text_areas,
                &mut self.swash_cache,
            )
            .map_err(|error| RenderError::new("prepare terminal text", error))?;
        if let Some(rect) = self.selector.rect {
            self.selector_text_renderer
                .prepare(
                    &self.device,
                    &self.queue,
                    &mut self.font_system,
                    &mut self.text_atlas,
                    &self.viewport,
                    [TextArea {
                        buffer: &self.selector.text,
                        left: rect.x as f32 + 16.0,
                        top: rect.y as f32 + 12.0,
                        scale: 1.0,
                        bounds: pane_bounds(rect),
                        default_color: glyph_color(self.style.foreground, 255),
                        custom_glyphs: &[],
                    }],
                    &mut self.swash_cache,
                )
                .map_err(|error| RenderError::new("prepare selector text", error))?;
        }

        let view = frame.texture.create_view(&TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("toyoterm frame encoder"),
            });
        if let Some(background) = &self.background {
            background.update(&self.queue, &self.style, &self.configuration);
        }
        let ui_vertices = self.ui_vertices();
        let ui_buffer = (!ui_vertices.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("toyoterm UI vertices"),
                    contents: bytemuck::cast_slice(&ui_vertices),
                    usage: BufferUsages::VERTEX,
                })
        });
        let transparent_vertices = self.transparent_cell_vertices();
        let transparent_buffer = (!transparent_vertices.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("toyoterm transparent-cell vertices"),
                    contents: bytemuck::cast_slice(&transparent_vertices),
                    usage: BufferUsages::VERTEX,
                })
        });
        let selector_vertices = self.selector_vertices();
        let inactive_vertices = inactive_window_vertices(
            self.configuration.width,
            self.configuration.height,
            self.window.has_focus(),
        );
        let inactive_buffer = (!inactive_vertices.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("toyoterm inactive window vertices"),
                    contents: bytemuck::cast_slice(&inactive_vertices),
                    usage: BufferUsages::VERTEX,
                })
        });
        let selector_buffer = (!selector_vertices.is_empty()).then(|| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("toyoterm selector vertices"),
                    contents: bytemuck::cast_slice(&selector_vertices),
                    usage: BufferUsages::VERTEX,
                })
        });
        {
            let color_attachments = [Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(self.clear_color),
                    store: StoreOp::Store,
                },
            })];
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("toyoterm frame pass"),
                color_attachments: &color_attachments,
                ..Default::default()
            });
            if let Some(background) = &self.background {
                background.draw(&mut pass);
            }
            if let Some(transparent_buffer) = transparent_buffer.as_ref() {
                pass.set_pipeline(if self.background.is_some() {
                    &self.ui_pipeline
                } else {
                    &self.transparent_cell_pipeline
                });
                pass.set_vertex_buffer(0, transparent_buffer.slice(..));
                pass.draw(0..transparent_vertices.len() as u32, 0..1);
            }
            if let Some(ui_buffer) = ui_buffer.as_ref() {
                pass.set_pipeline(&self.ui_pipeline);
                pass.set_vertex_buffer(0, ui_buffer.slice(..));
                pass.draw(0..ui_vertices.len() as u32, 0..1);
            }
            for pane in self.panes.values() {
                let right = pane
                    .rect
                    .x
                    .saturating_add(pane.rect.width)
                    .min(self.configuration.width);
                let bottom = pane
                    .rect
                    .y
                    .saturating_add(pane.rect.height)
                    .min(self.configuration.height);
                if right <= pane.rect.x || bottom <= pane.rect.y {
                    continue;
                }
                pass.set_scissor_rect(
                    pane.rect.x,
                    pane.rect.y,
                    right - pane.rect.x,
                    bottom - pane.rect.y,
                );
                for (image, gpu) in &pane.images {
                    let gpu = gpu
                        .as_ref()
                        .expect("terminal images are uploaded after surface acquisition");
                    gpu.update(
                        &self.queue,
                        image,
                        pane.rect,
                        pane.layout,
                        &self.configuration,
                    );
                    gpu.draw(&mut pass);
                }
            }
            pass.set_scissor_rect(0, 0, self.configuration.width, self.configuration.height);
            self.text_renderer
                .render(&self.text_atlas, &self.viewport, &mut pass)
                .map_err(|error| RenderError::new("render terminal text", error))?;
            if let Some(selector_buffer) = selector_buffer.as_ref() {
                pass.set_pipeline(&self.ui_pipeline);
                pass.set_vertex_buffer(0, selector_buffer.slice(..));
                pass.draw(0..selector_vertices.len() as u32, 0..1);
                self.selector_text_renderer
                    .render(&self.text_atlas, &self.viewport, &mut pass)
                    .map_err(|error| RenderError::new("render selector text", error))?;
            }
            // Apply after every layer, including images and modal UI.
            if let Some(inactive_buffer) = inactive_buffer.as_ref() {
                pass.set_pipeline(&self.inactive_window_pipeline);
                pass.set_vertex_buffer(0, inactive_buffer.slice(..));
                pass.draw(0..inactive_vertices.len() as u32, 0..1);
            }
        }
        {
            let _submit = performance::Stage::new("gpu_submit");
            self.queue.submit([encoder.finish()]);
        }
        {
            let _present = performance::Stage::new("present");
            self.queue.present(frame);
        }

        if suboptimal {
            self.surface.configure(&self.device, &self.configuration);
        }
        self.text_atlas.trim();
        Ok(RenderOutcome::Presented)
    }

    fn ui_vertices(&self) -> Vec<UiVertex> {
        let mut vertices = Vec::new();
        let width = self.configuration.width;

        if let Some(first) = self.workspaces.values().next() {
            push_ui_rect(
                &mut vertices,
                PaneRect::new(0, first.rect.y, width, first.rect.height),
                rgba(self.style.workspace_bar, 0.96),
                self.configuration.width,
                self.configuration.height,
            );
        }
        for workspace in self.workspaces.values() {
            if workspace.active {
                push_ui_rect(
                    &mut vertices,
                    PaneRect::new(
                        workspace.rect.x.saturating_add(4),
                        workspace
                            .rect
                            .y
                            .saturating_add(workspace.rect.height.saturating_sub(2)),
                        workspace.rect.width.saturating_sub(8),
                        2,
                    ),
                    rgba(self.style.selection, 0.9),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
        }

        if let Some(first) = self.tabs.values().next() {
            push_ui_rect(
                &mut vertices,
                PaneRect::new(0, first.rect.y, width, first.rect.height),
                rgba(self.style.tab_bar, 0.98),
                self.configuration.width,
                self.configuration.height,
            );
        }
        for tab in self.tabs.values() {
            let fill = tab_fill_color(&self.style, tab.background, tab.active);
            push_ui_rect(
                &mut vertices,
                inset_rect(tab.rect, 1, 1, 1, 0),
                fill,
                self.configuration.width,
                self.configuration.height,
            );
            if let Some(indicator) = tab.indicator {
                push_ui_rect(
                    &mut vertices,
                    tab_indicator_rect(tab.rect),
                    rgba(indicator, 1.0),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            push_ui_rect(
                &mut vertices,
                PaneRect::new(
                    tab.rect.x.saturating_add(tab.rect.width.saturating_sub(1)),
                    tab.rect.y.saturating_add(5),
                    1,
                    tab.rect.height.saturating_sub(10),
                ),
                rgba(self.style.foreground, 0.2),
                self.configuration.width,
                self.configuration.height,
            );
            if tab.active {
                push_ui_rect(
                    &mut vertices,
                    PaneRect::new(
                        tab.rect.x.saturating_add(1),
                        tab.rect.y.saturating_add(tab.rect.height.saturating_sub(3)),
                        tab.rect.width.saturating_sub(2),
                        3,
                    ),
                    rgba(self.style.selection, 1.0),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
        }

        for pane in self.panes.values() {
            if let Some(background) = pane_background_override(&self.style, pane.colors) {
                if pane.transparent_backgrounds.is_empty() {
                    push_ui_rect(
                        &mut vertices,
                        pane.rect,
                        rgba(background, 1.0),
                        self.configuration.width,
                        self.configuration.height,
                    );
                } else {
                    let content_right = pane.content_rect.x.saturating_add(pane.content_rect.width);
                    let content_bottom =
                        pane.content_rect.y.saturating_add(pane.content_rect.height);
                    let pane_right = pane.rect.x.saturating_add(pane.rect.width);
                    let pane_bottom = pane.rect.y.saturating_add(pane.rect.height);
                    for rect in [
                        PaneRect::new(
                            pane.rect.x,
                            pane.rect.y,
                            pane.rect.width,
                            pane.content_rect.y.saturating_sub(pane.rect.y),
                        ),
                        PaneRect::new(
                            pane.rect.x,
                            content_bottom,
                            pane.rect.width,
                            pane_bottom.saturating_sub(content_bottom),
                        ),
                        PaneRect::new(
                            pane.rect.x,
                            pane.content_rect.y,
                            pane.content_rect.x.saturating_sub(pane.rect.x),
                            pane.content_rect.height,
                        ),
                        PaneRect::new(
                            content_right,
                            pane.content_rect.y,
                            pane_right.saturating_sub(content_right),
                            pane.content_rect.height,
                        ),
                    ] {
                        push_ui_rect(
                            &mut vertices,
                            rect,
                            rgba(background, 1.0),
                            self.configuration.width,
                            self.configuration.height,
                        );
                    }
                }
            }
            for (rect, color) in &pane.backgrounds {
                push_ui_rect(
                    &mut vertices,
                    *rect,
                    rgba(*color, 1.0),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            if let Some(rect) = pane.cursor_line_highlight {
                push_ui_rect(
                    &mut vertices,
                    rect,
                    rgba(self.style.selection, 0.18),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            for rect in &pane.selection_highlights {
                let (color, alpha) = pane
                    .colors
                    .selection_background
                    .map_or((self.style.selection, 210.0 / 255.0), |color| (color, 1.0));
                push_ui_rect(
                    &mut vertices,
                    *rect,
                    rgba(color, alpha),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            for (rect, color) in &pane.selection_reverse_backgrounds {
                push_ui_rect(
                    &mut vertices,
                    *rect,
                    rgba(*color, 1.0),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            for (rect, active) in &pane.search_highlights {
                push_ui_rect(
                    &mut vertices,
                    *rect,
                    if *active {
                        rgba(self.style.search_match_active, 0.72)
                    } else {
                        rgba(self.style.search_match, 0.38)
                    },
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            for (rect, exit_status) in &pane.command_zone_markers {
                let color = match exit_status {
                    Some(0) => pane.colors.ansi[2],
                    Some(_) => pane.colors.ansi[1],
                    None => pane.colors.foreground,
                };
                push_ui_rect(
                    &mut vertices,
                    *rect,
                    rgba(color, 0.72),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            if pane.visual_bell
                && let Some(color) = pane.colors.visual_bell
            {
                push_ui_rect(
                    &mut vertices,
                    pane.rect,
                    rgba(color, 0.35),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            if pane.cursor_fireworks {
                for (rect, color) in cursor_firework_rects(pane.rect, pane.layout, pane.cursor) {
                    push_ui_rect(
                        &mut vertices,
                        rect,
                        rgba(color, 0.92),
                        self.configuration.width,
                        self.configuration.height,
                    );
                }
            }
        }

        for pane in self.panes.values().filter(|pane| pane.active) {
            let border_width = (f64::from(self.style.active_pane_border_width)
                * self.window.scale_factor())
            .round()
            .max(0.0) as u32;
            for rect in pane_border_rects(pane.rect, border_width) {
                push_ui_rect(
                    &mut vertices,
                    rect,
                    rgba(
                        if pane.zoomed {
                            self.style.zoomed_pane_border
                        } else {
                            self.style.pane_border
                        },
                        0.95,
                    ),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
        }

        for status_bar in &self.status_bars {
            let rect = status_bar.rect;
            push_ui_rect(
                &mut vertices,
                rect,
                rgba(self.style.status_bar, 0.96),
                self.configuration.width,
                self.configuration.height,
            );
            let separator = match status_bar.edge {
                StatusBarEdge::Top => PaneRect::new(
                    rect.x,
                    rect.y.saturating_add(rect.height.saturating_sub(1)),
                    rect.width,
                    1,
                ),
                StatusBarEdge::Bottom => PaneRect::new(rect.x, rect.y, rect.width, 1),
            };
            push_ui_rect(
                &mut vertices,
                separator,
                rgba(self.style.foreground, 0.14),
                self.configuration.width,
                self.configuration.height,
            );
        }

        vertices
    }

    fn transparent_cell_vertices(&self) -> Vec<UiVertex> {
        let mut vertices = Vec::new();
        let preserve_background_image = self.background.is_some();
        for pane in self.panes.values() {
            for (rect, color, opacity) in &pane.transparent_backgrounds {
                let fill = transparent_cell_fill(
                    *color,
                    *opacity,
                    self.configuration.alpha_mode,
                    preserve_background_image,
                );
                push_ui_rect(
                    &mut vertices,
                    *rect,
                    fill,
                    self.configuration.width,
                    self.configuration.height,
                );
            }
        }
        vertices
    }

    fn selector_vertices(&self) -> Vec<UiVertex> {
        let mut vertices = Vec::new();
        if let Some(rect) = self.selector.rect {
            push_ui_rect(
                &mut vertices,
                PaneRect::new(0, 0, self.configuration.width, self.configuration.height),
                [0.0, 0.0, 0.0, 0.58],
                self.configuration.width,
                self.configuration.height,
            );
            push_ui_rect(
                &mut vertices,
                rect,
                rgba(self.style.background, 0.99),
                self.configuration.width,
                self.configuration.height,
            );
            if let Some(selected) = self.selector.selected_rect {
                push_ui_rect(
                    &mut vertices,
                    selected,
                    rgba(self.style.selection, 0.48),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
            for border in [
                PaneRect::new(rect.x, rect.y, rect.width, 1),
                PaneRect::new(
                    rect.x,
                    rect.y.saturating_add(rect.height.saturating_sub(1)),
                    rect.width,
                    1,
                ),
                PaneRect::new(rect.x, rect.y, 1, rect.height),
                PaneRect::new(
                    rect.x.saturating_add(rect.width.saturating_sub(1)),
                    rect.y,
                    1,
                    rect.height,
                ),
            ] {
                push_ui_rect(
                    &mut vertices,
                    border,
                    rgba(self.style.foreground, 0.32),
                    self.configuration.width,
                    self.configuration.height,
                );
            }
        }

        vertices
    }

    fn recreate_surface(&mut self) -> Result<(), RenderError> {
        self.surface = self
            .instance
            .create_surface(self.window.clone())
            .map_err(|error| RenderError::new("recreate GPU surface", error))?;
        self.surface.configure(&self.device, &self.configuration);
        Ok(())
    }
}

pub(super) fn renderer_device_limits() -> wgpu::Limits {
    wgpu::Limits {
        // DX12 allocates its shader-visible descriptor heap up front. The
        // default million entries waste memory even for one idle pane. Keep
        // room for tens of thousands of image/text bind groups without that
        // allocation; this limit has no effect on the other backends.
        #[cfg(target_os = "windows")]
        max_non_sampler_bindings: 65_536,
        ..Default::default()
    }
}

pub(super) fn renderer_instance_descriptor() -> wgpu::InstanceDescriptor {
    let descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    #[cfg(target_os = "windows")]
    {
        let mut descriptor = descriptor;
        // The window uses WS_EX_NOREDIRECTIONBITMAP. Pair it exclusively with
        // DirectComposition, not Vulkan WSI or DX12's opaque HWND swapchain.
        descriptor.backends = wgpu::Backends::DX12;
        descriptor.backend_options.dx12.presentation_system =
            wgpu::Dx12SwapchainKind::DxgiFromVisual;
        descriptor
    }
    #[cfg(target_os = "macos")]
    {
        let mut descriptor = descriptor;
        // Avoid initializing unused Vulkan and GLES instances alongside Metal.
        descriptor.backends = wgpu::Backends::METAL;
        descriptor
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    descriptor
}

pub(super) fn measure_cell_width(
    font_system: &mut FontSystem,
    font_family: &str,
    font_weight: u16,
    font_size: f32,
) -> f32 {
    let font_size = font_size.max(1.0);
    let font_family = resolved_font_family_name(font_system.db(), font_family, font_weight);
    // Populate the probe before shaping so the empty default buffer cannot
    // load a font for its ellipsis using the default attributes.
    let mut probe = Buffer::new_empty(Metrics::new(font_size, font_size * 2.0));
    probe.set_wrap(Wrap::None);
    probe.set_text(
        "0",
        &Attrs::new()
            .family(resolve_font_family(&font_family))
            .weight(Weight(font_weight)),
        Shaping::Advanced,
        None,
    );
    probe.shape_until_scroll(font_system, false);
    probe
        .layout_runs()
        .next()
        .map(|run| run.line_w)
        .filter(|width| width.is_finite() && *width >= 1.0)
        .unwrap_or(font_size * (9.0 / 14.0))
}
