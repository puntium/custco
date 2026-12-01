//! App icons, found the freedesktop way: an app's `.desktop` file names its icon, and icon
//! themes hold that icon at various sizes. The `.desktop` file is the one named after the app,
//! or failing that one whose `StartupWMClass` is the app, as a Flatpak's is. PNG and SVG icons
//! are read. An SVG is drawn at the size asked for, so it counts as an exact fit. Text in an
//! SVG isn't drawn.
//!
//! [`IconCache`] is shared across the task bar and the overlays and runs `.desktop` indexing,
//! theme lookups, PNG decoding and SVG rasterization on a background thread so frame painting
//! never stalls on disk I/O or `resvg`.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::mpsc,
    time::SystemTime,
};

use smithay::reexports::calloop::channel::Sender;

use crate::{
    protocols::toplevel_icon::OwnIcon,
    ui::paint::{Canvas, Rgb},
};

/// How many decoded icons the shared cache keeps before evicting the least recently used half,
/// so an app that keeps redrawing its icon doesn't fill memory with old ones while active icons
/// stay warm.
const ICONS_KEPT: usize = 512;

/// An icon's pixels, with straight (not premultiplied) alpha.
pub struct Icon {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<[f32; 4]>,
}

/// The icons a window comes with besides its app's: the one a window rule gives it, and the
/// one it has set for itself.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct WindowIcon {
    pub ruled: Option<String>,
    pub own: Option<OwnIcon>,
}

/// What [`IconCache::lookup`] knows about an icon right now.
pub(crate) enum Lookup<'a> {
    /// Looked up already: either the decoded icon, or confirmed absent.
    Ready(Option<&'a Icon>),
    /// Queued on the background thread; draw the fallback tile for this frame.
    Pending,
}

/// An icon decoded on the background thread, sent back to the main loop to store and redraw.
pub struct LoadedIcon {
    key: (String, i32),
    icon: Option<Icon>,
}

struct Request {
    key: (String, i32),
    icon: WindowIcon,
    app_id: Option<String>,
    process: String,
    size: i32,
}

struct Cached {
    icon: Option<Icon>,
    used: u64,
}

/// Shared cache of decoded app icons across the task bar and overlays, backed by a worker
/// thread that handles all filesystem I/O and PNG/SVG decoding off the render thread.
pub struct IconCache {
    entries: HashMap<(String, i32), Cached>,
    in_flight: HashSet<(String, i32)>,
    requests: mpsc::Sender<Request>,
    /// Bumped each time a background lookup finishes with an icon, so painters know to repaint
    /// buffers that were drawn with a fallback tile while the lookup was pending.
    revision: u64,
    use_counter: u64,
}

impl IconCache {
    /// Starts the icon worker thread and returns a cache that talks to it. `loaded` is woken
    /// on the main event loop whenever a lookup finishes.
    pub fn new(loaded: Sender<LoadedIcon>) -> Self {
        Self::with_dirs(loaded, data_dirs())
    }

    fn with_dirs(loaded: Sender<LoadedIcon>, dirs: Vec<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel::<Request>();
        let spawned = std::thread::Builder::new()
            .name("icons".into())
            .spawn(move || worker_loop(rx, loaded, dirs));
        if let Err(error) = spawned {
            tracing::warn!(%error, "couldn't start the icon loader thread");
        }
        Self {
            entries: HashMap::new(),
            in_flight: HashSet::new(),
            requests: tx,
            revision: 0,
            use_counter: 0,
        }
    }

    /// Monotonically increasing counter bumped whenever a loaded icon arrives from the worker.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Looks up a window's icon at `size` pixels across. Returns immediately on a cache hit
    /// (or for an in-memory `xdg-toplevel-icon` buffer with no rule override), and otherwise
    /// queues a deduplicated lookup on the background thread and returns [`Lookup::Pending`].
    pub(crate) fn lookup(
        &mut self,
        icon: &WindowIcon,
        app_id: Option<&str>,
        process: &str,
        size: i32,
    ) -> Lookup<'_> {
        let key = (icon_key(icon, app_id, process), size);
        if self.entries.contains_key(&key) {
            self.use_counter += 1;
            let used = self.use_counter;
            let entry = self.entries.get_mut(&key).expect("just checked");
            entry.used = used;
            return Lookup::Ready(entry.icon.as_ref());
        }

        // A client-supplied shm buffer needs no disk I/O or SVG decoding when no window rule
        // overrides it, so downscaling it inline avoids a one-frame fallback flash when an app
        // updates its dynamic icon (e.g. an unread count).
        if icon.ruled.is_none() {
            if let Some(decoded) = icon.own.as_ref().and_then(|own| own.from_buffers(size)) {
                self.insert(key.clone(), Some(decoded));
                return Lookup::Ready(self.entries[&key].icon.as_ref());
            }
        }

        if self.in_flight.insert(key.clone()) {
            let request = Request {
                key: key.clone(),
                icon: icon.clone(),
                app_id: app_id.map(str::to_owned),
                process: process.to_owned(),
                size,
            };
            if self.requests.send(request).is_err() {
                self.in_flight.remove(&key);
                return Lookup::Ready(None);
            }
        }
        Lookup::Pending
    }

    /// Stores a completed lookup from the worker thread. Returns whether an icon was found,
    /// meaning anything that drew a fallback tile for it should redraw.
    pub fn finish(&mut self, loaded: LoadedIcon) -> bool {
        self.in_flight.remove(&loaded.key);
        let found = loaded.icon.is_some();
        self.insert(loaded.key, loaded.icon);
        if found {
            self.revision += 1;
        }
        found
    }

    fn insert(&mut self, key: (String, i32), icon: Option<Icon>) {
        if self.entries.len() >= ICONS_KEPT && !self.entries.contains_key(&key) {
            self.evict_oldest_half();
        }
        self.use_counter += 1;
        self.entries.insert(
            key,
            Cached {
                icon,
                used: self.use_counter,
            },
        );
    }

    fn evict_oldest_half(&mut self) {
        let mut uses: Vec<u64> = self.entries.values().map(|entry| entry.used).collect();
        if uses.is_empty() {
            return;
        }
        let mid = uses.len() / 2;
        let (_, &mut cutoff, _) = uses.select_nth_unstable(mid);
        self.entries.retain(|_, entry| entry.used > cutoff);
    }
}

fn worker_loop(rx: mpsc::Receiver<Request>, loaded: Sender<LoadedIcon>, dirs: Vec<PathBuf>) {
    let mut index = DesktopIndex::load(&dirs);
    for request in rx {
        index.refresh_if_changed(&dirs);
        let icon = resolve_request(&request, &index, &dirs);
        if loaded
            .send(LoadedIcon {
                key: request.key,
                icon,
            })
            .is_err()
        {
            break;
        }
    }
}

/// Resolves a window's icon: the one a window rule gives it, or else the one it set for
/// itself, or else its app's, if one can be found.
fn resolve_request(request: &Request, index: &DesktopIndex, dirs: &[PathBuf]) -> Option<Icon> {
    let app_id = request.app_id.as_deref();
    let process = request.process.as_str();
    let pixels = request.size;

    let ruled = request.icon.ruled.as_deref().and_then(|name| {
        let found = named_in(name, pixels, dirs);
        if found.is_none() {
            // Logged so a rule whose icon never shows says why.
            tracing::warn!(
                icon = name,
                app_id,
                process,
                "a window rule's icon wasn't found, so the window keeps its own"
            );
        }
        found
    });
    ruled
        .or_else(|| {
            request.icon.own.as_ref().and_then(|own| {
                own.from_buffers(pixels)
                    .or_else(|| own.name().and_then(|name| named_in(name, pixels, dirs)))
            })
        })
        .or_else(|| find_in(app_id, process, pixels, index, dirs))
}

/// What a window's icon is kept under: the icon it set for itself, or else its app, after
/// the icon a window rule gives it when one does, since a rule's icon that can't be found
/// leaves the window with the other.
pub(crate) fn icon_key(icon: &WindowIcon, app_id: Option<&str>, process: &str) -> String {
    let unruled = match &icon.own {
        Some(own) => own.key(),
        None => format!("{}\0{process}", app_id.unwrap_or_default()),
    };
    match &icon.ruled {
        Some(ruled) => format!("\0ruled\0{ruled}\0{unruled}"),
        None => unruled,
    }
}

/// Blends `icon` onto the canvas with its top-left corner at (`left`, `top`), with its colours
/// put through `tint` if there is one.
pub(crate) fn draw_icon(
    canvas: &mut Canvas,
    icon: &Icon,
    left: i32,
    top: i32,
    tint: Option<fn(Rgb) -> Rgb>,
) {
    for y in 0..icon.height {
        for x in 0..icon.width {
            let [r, g, b, a] = icon.pixels[(y * icon.width + x) as usize];
            if a <= 0.0 {
                continue;
            }
            let color = tint.map_or([r, g, b], |tint| tint([r, g, b]));
            canvas.blend(left + x, top + y, color, a);
        }
    }
}

/// Cached index of `.desktop` files across the XDG `applications/` directories, so unknown app
/// IDs don't trigger a full directory scan on every lookup. Refreshes automatically if any
/// `applications/` directory's modification time changes.
struct DesktopIndex {
    /// `<stem>` of `<stem>.desktop` -> `Icon=`.
    by_id: HashMap<String, String>,
    /// Lowercased `StartupWMClass=` -> `Icon=`.
    by_wm_class: HashMap<String, String>,
    /// Last seen modification time of each `<dir>/applications`.
    mtimes: Vec<Option<SystemTime>>,
}

impl DesktopIndex {
    fn load(dirs: &[PathBuf]) -> Self {
        let mut by_id = HashMap::new();
        let mut by_wm_class = HashMap::new();
        let mtimes = applications_mtimes(dirs);

        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir.join("applications")) else {
                continue;
            };
            // In name order, so which file wins doesn't change from one run to the next.
            let mut paths: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "desktop"))
                .collect();
            paths.sort();

            for path in paths {
                let Ok(contents) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Some(icon) = desktop_entry_value(&contents, "Icon") else {
                    continue;
                };
                if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                    by_id.entry(stem.to_owned()).or_insert_with(|| icon.clone());
                }
                if let Some(class) = desktop_entry_value(&contents, "StartupWMClass") {
                    by_wm_class
                        .entry(class.to_ascii_lowercase())
                        .or_insert(icon);
                }
            }
        }

        Self {
            by_id,
            by_wm_class,
            mtimes,
        }
    }

    fn refresh_if_changed(&mut self, dirs: &[PathBuf]) {
        if applications_mtimes(dirs) != self.mtimes {
            *self = Self::load(dirs);
        }
    }

    /// The `Icon=` of `<app>.desktop`, or failing that of a desktop file whose
    /// `StartupWMClass` matches `app` (case-insensitively).
    fn icon_for(&self, app: &str) -> Option<&str> {
        self.by_id
            .get(app)
            .or_else(|| self.by_wm_class.get(&app.to_ascii_lowercase()))
            .map(String::as_str)
    }
}

fn applications_mtimes(dirs: &[PathBuf]) -> Vec<Option<SystemTime>> {
    dirs.iter()
        .map(|dir| {
            std::fs::metadata(dir.join("applications"))
                .and_then(|meta| meta.modified())
                .ok()
        })
        .collect()
}

/// The icon for an app, `size` pixels across, trying its app ID and process name in turn.
fn find_in(
    app_id: Option<&str>,
    process: &str,
    size: i32,
    index: &DesktopIndex,
    dirs: &[PathBuf],
) -> Option<Icon> {
    let names = icon_names(app_id, process, index);
    let path = names.iter().find_map(|name| icon_path(name, size, dirs))?;
    load(&path, size)
}

/// The icon called `name` in the icon themes, `size` pixels across.
fn named_in(name: &str, size: i32, dirs: &[PathBuf]) -> Option<Icon> {
    load(&icon_path(name, size, dirs)?, size)
}

/// The icon in the file at `path`, `size` pixels across.
fn load(path: &Path, size: i32) -> Option<Icon> {
    let icon = if is_svg(path) {
        load_svg(path, size)?
    } else {
        load_png(path)?
    };
    Some(icon.fit(size))
}

/// Icon names to try, the one its `.desktop` file gives first.
fn icon_names(app_id: Option<&str>, process: &str, index: &DesktopIndex) -> Vec<String> {
    let mut names = Vec::new();
    let mut push = |name: String| {
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    };
    let apps: Vec<&str> = app_id.into_iter().chain([process]).collect();
    for app in &apps {
        if let Some(icon) = index.icon_for(app) {
            push(icon.to_owned());
        }
    }
    for app in &apps {
        push(app.to_string());
        push(app.to_lowercase());
    }
    names
}

/// The directories that hold `applications/` and `icons/`, the user's own first.
fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(home) => dirs.push(PathBuf::from(home)),
        None => {
            if let Some(home) = std::env::var_os("HOME") {
                dirs.push(Path::new(&home).join(".local/share"));
            }
        }
    }
    let system = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    dirs.extend(
        system
            .split(':')
            .filter(|d| !d.is_empty())
            .map(PathBuf::from),
    );
    dirs
}

/// The `StartupWMClass` of `<id>.desktop`, wherever it is: what its app's windows go by, when
/// that isn't the file's name.
pub fn startup_wm_class(id: &str) -> Option<String> {
    data_dirs().iter().find_map(|dir| {
        let path = dir.join("applications").join(format!("{id}.desktop"));
        let contents = std::fs::read_to_string(path).ok()?;
        desktop_entry_value(&contents, "StartupWMClass")
    })
}

/// What `key` is set to in a desktop file's `[Desktop Entry]` group.
fn desktop_entry_value(contents: &str, key: &str) -> Option<String> {
    let mut in_entry = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(value) = line.strip_prefix(key) {
            let value = value.trim_start();
            if let Some(value) = value.strip_prefix('=') {
                let value = value.trim();
                return (!value.is_empty()).then(|| value.to_string());
            }
        }
    }
    None
}

/// Whether an icon file is an SVG, going by its name.
fn is_svg(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "svg")
}

/// Where the file of icon `name` nearest `size` is, in the hicolor theme if it has one, else
/// in any other theme, else among the pixmaps. An SVG fits any size exactly.
fn icon_path(name: &str, size: i32, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.starts_with('/') {
        let path = Path::new(name);
        let readable = is_svg(path) || path.extension().is_some_and(|ext| ext == "png");
        return (readable && path.is_file()).then(|| path.to_path_buf());
    }

    let file = format!("{name}.png");
    let svg = format!("{name}.svg");
    let mut themes = BTreeSet::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir.join("icons")) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(theme) = entry.file_name().into_string() {
                themes.insert(theme);
            }
        }
    }
    let others = themes.iter().filter(|theme| *theme != "hicolor");
    let ordered = ["hicolor".to_string()]
        .iter()
        .chain(others)
        .cloned()
        .collect::<Vec<_>>();

    for theme in ordered {
        let mut found: Vec<(i32, PathBuf)> = Vec::new();
        for dir in dirs {
            let theme_dir = dir.join("icons").join(&theme);
            let Ok(entries) = std::fs::read_dir(&theme_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let apps = entry.path().join("apps");
                if let Some(pixels) = size_dir_pixels(&entry.file_name().to_string_lossy()) {
                    let path = apps.join(&file);
                    if path.is_file() {
                        found.push((pixels, path));
                    }
                }
                // In `scalable`, or in a size's directory, where some themes put them.
                let path = apps.join(&svg);
                if path.is_file() {
                    found.push((size, path));
                }
            }
        }
        if let Some(path) = nearest(found, size) {
            return Some(path);
        }
    }

    dirs.iter()
        .flat_map(|dir| [&file, &svg].map(|file| dir.join("pixmaps").join(file)))
        .find(|path| path.is_file())
}

/// How many pixels across the icons in a theme's `48x48` or `48x48@2` directory are.
fn size_dir_pixels(dir: &str) -> Option<i32> {
    let (size, scale) = dir.split_once('@').unwrap_or((dir, "1"));
    let (width, height) = size.split_once('x')?;
    if width != height {
        return None;
    }
    Some(width.parse::<i32>().ok()? * scale.parse::<i32>().ok()?)
}

/// The icon nearest `size`, preferring one at least that big, which shrinks better than a
/// smaller one grows.
fn nearest(found: Vec<(i32, PathBuf)>, size: i32) -> Option<PathBuf> {
    found
        .into_iter()
        .min_by_key(|(pixels, _)| {
            if *pixels >= size {
                (0, pixels - size)
            } else {
                (1, size - pixels)
            }
        })
        .map(|(_, path)| path)
}

/// Draws the SVG at `path` to fit in `size` pixels square, keeping its shape.
fn load_svg(path: &Path, size: i32) -> Option<Icon> {
    use resvg::{tiny_skia, usvg};

    let data = std::fs::read(path).ok()?;
    let options = usvg::Options {
        // For images the SVG refers to by a relative path.
        resources_dir: path.parent().map(Path::to_path_buf),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_data(&data, &options).ok()?;
    let drawn = tree.size();
    let factor = size as f32 / drawn.width().max(drawn.height());
    let width = ((drawn.width() * factor).round() as u32).max(1);
    let height = ((drawn.height() * factor).round() as u32).max(1);
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(factor, factor),
        &mut pixmap.as_mut(),
    );

    let pixels = pixmap
        .pixels()
        .iter()
        .map(|pixel| {
            let color = pixel.demultiply();
            let channel = |byte: u8| byte as f32 / 255.0;
            [
                channel(color.red()),
                channel(color.green()),
                channel(color.blue()),
                channel(color.alpha()),
            ]
        })
        .collect();
    Some(Icon {
        width: width as i32,
        height: height as i32,
        pixels,
    })
}

fn load_png(path: &Path) -> Option<Icon> {
    let file = File::open(path).ok()?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).ok()?;
    let bytes = &buffer[..info.buffer_size()];

    let channel = |byte: u8| byte as f32 / 255.0;
    let pixels: Vec<[f32; 4]> = match info.color_type {
        png::ColorType::Rgba => pixels_of::<4>(bytes, |p| {
            [channel(p[0]), channel(p[1]), channel(p[2]), channel(p[3])]
        }),
        png::ColorType::Rgb => pixels_of::<3>(bytes, |p| {
            [channel(p[0]), channel(p[1]), channel(p[2]), 1.0]
        }),
        png::ColorType::GrayscaleAlpha => pixels_of::<2>(bytes, |p| {
            [channel(p[0]), channel(p[0]), channel(p[0]), channel(p[1])]
        }),
        png::ColorType::Grayscale => bytes
            .iter()
            .map(|&p| [channel(p), channel(p), channel(p), 1.0])
            .collect(),
        png::ColorType::Indexed => return None,
    };
    let (width, height) = (info.width as i32, info.height as i32);
    if pixels.len() != (width * height) as usize {
        return None;
    }
    Some(Icon {
        width,
        height,
        pixels,
    })
}

/// The pixels in `bytes`, `N` bytes each, as `pixel` reads them.
fn pixels_of<const N: usize>(bytes: &[u8], pixel: impl Fn(&[u8; N]) -> [f32; 4]) -> Vec<[f32; 4]> {
    bytes.as_chunks::<N>().0.iter().map(pixel).collect()
}

impl Icon {
    /// The icon scaled to fit in `size` pixels square, keeping its shape. Each new pixel
    /// averages the old ones it covers, so shrinking stays smooth.
    pub(crate) fn fit(self, size: i32) -> Icon {
        let longest = self.width.max(self.height).max(1);
        if longest == size {
            return self;
        }
        let factor = size as f32 / longest as f32;
        let width = ((self.width as f32 * factor).round() as i32).max(1);
        let height = ((self.height as f32 * factor).round() as i32).max(1);
        let (sx, sy) = (
            self.width as f32 / width as f32,
            self.height as f32 / height as f32,
        );
        // Enough samples per new pixel to cover every old one it spans.
        let n = (sx.max(sy).ceil() as usize).clamp(1, 8);

        let mut pixels = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                // Averaged premultiplied, so transparent pixels don't bleed their colour in.
                let mut sum = [0.0f32; 4];
                for i in 0..n * n {
                    let fx = (x as f32 + ((i % n) as f32 + 0.5) / n as f32) * sx;
                    let fy = (y as f32 + ((i / n) as f32 + 0.5) / n as f32) * sy;
                    let px = (fx as i32).clamp(0, self.width - 1);
                    let py = (fy as i32).clamp(0, self.height - 1);
                    let [r, g, b, a] = self.pixels[(py * self.width + px) as usize];
                    sum[0] += r * a;
                    sum[1] += g * a;
                    sum[2] += b * a;
                    sum[3] += a;
                }
                let count = (n * n) as f32;
                let alpha = sum[3] / count;
                let pixel = if alpha > 0.0 {
                    [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3], alpha]
                } else {
                    [0.0; 4]
                };
                pixels.push(pixel);
            }
        }
        Icon {
            width,
            height,
            pixels,
        }
    }
}

#[cfg(test)]
mod tests {
    use smithay::reexports::calloop::channel;

    use super::*;

    #[test]
    fn the_desktop_entrys_icon_is_read_and_other_groups_are_skipped() {
        let contents =
            "[Desktop Entry]\nName=Foot\nIcon = foot\n[Desktop Action new]\nIcon=other\n";
        assert_eq!(
            desktop_entry_value(contents, "Icon").as_deref(),
            Some("foot")
        );
        assert_eq!(
            desktop_entry_value("[Desktop Action x]\nIcon=a\n", "Icon"),
            None
        );
        assert_eq!(
            desktop_entry_value("[Desktop Entry]\nIconic=a\n", "Icon"),
            None
        );
    }

    #[test]
    fn a_desktop_file_is_found_by_its_startup_wm_class_unless_one_has_the_apps_name() {
        let dir = std::env::temp_dir().join(format!("custco-wmclass-{}", std::process::id()));
        let (user, system) = (dir.join("user"), dir.join("system"));
        for data in [&user, &system] {
            std::fs::create_dir_all(data.join("applications")).unwrap();
        }
        let write = |data: &Path, file: &str, contents: &str| {
            std::fs::write(data.join("applications").join(file), contents).unwrap();
        };
        write(
            &system,
            "com.spotify.Client.desktop",
            "[Desktop Entry]\nIcon=com.spotify.Client\nStartupWMClass=spotify\n",
        );
        write(&system, "other.desktop", "[Desktop Entry]\nIcon=other\n");
        let dirs = [user.clone(), system.clone()];

        let index = DesktopIndex::load(&dirs);
        assert_eq!(index.icon_for("spotify"), Some("com.spotify.Client"));
        assert_eq!(index.icon_for("Spotify"), Some("com.spotify.Client"));
        assert_eq!(index.icon_for("other"), Some("other"));
        assert_eq!(index.icon_for("absent"), None);

        // The user's own file for the class comes before the system's.
        write(
            &user,
            "mine.desktop",
            "[Desktop Entry]\nIcon=/home/me/spotify.png\nStartupWMClass=spotify\n",
        );
        let index = DesktopIndex::load(&dirs);
        assert_eq!(index.icon_for("spotify"), Some("/home/me/spotify.png"));

        // And a file named after the app comes before either.
        write(&system, "spotify.desktop", "[Desktop Entry]\nIcon=named\n");
        let index = DesktopIndex::load(&dirs);
        assert_eq!(index.icon_for("spotify"), Some("named"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn size_directories_say_how_big_their_icons_are() {
        assert_eq!(size_dir_pixels("48x48"), Some(48));
        assert_eq!(size_dir_pixels("128x128@2"), Some(256));
        assert_eq!(size_dir_pixels("scalable"), None);
        assert_eq!(size_dir_pixels("16x32"), None);
    }

    #[test]
    fn a_bigger_icon_beats_a_smaller_one_however_close() {
        let found = vec![
            (48, PathBuf::from("48")),
            (16, PathBuf::from("16")),
            (256, PathBuf::from("256")),
        ];
        assert_eq!(nearest(found.clone(), 64), Some(PathBuf::from("256")));
        assert_eq!(nearest(found.clone(), 40), Some(PathBuf::from("48")));
        assert_eq!(nearest(found, 1024), Some(PathBuf::from("256")));
    }

    #[test]
    fn an_svg_is_found_when_theres_no_png_and_drawn_at_the_size_asked_for() {
        let dir = std::env::temp_dir().join(format!("custco-icons-{}", std::process::id()));
        let apps = dir.join("icons/hicolor/scalable/apps");
        std::fs::create_dir_all(&apps).unwrap();
        // Twice as wide as tall: red on the left half, nothing on the right.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
            <rect width="100" height="100" fill="#ff0000"/></svg>"##;
        std::fs::write(apps.join("com.example.App.svg"), svg).unwrap();

        let dirs = [dir.clone()];
        let path = icon_path("com.example.App", 64, &dirs);
        assert_eq!(path, Some(apps.join("com.example.App.svg")));
        assert_eq!(icon_path("com.example.Other", 64, &dirs), None);

        let icon = load_svg(&path.unwrap(), 64).unwrap();
        assert_eq!((icon.width, icon.height), (64, 32));
        assert_eq!(icon.pixels[16 * 64 + 10], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(icon.pixels[16 * 64 + 50][3], 0.0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fitting_shrinks_by_averaging() {
        let icon = Icon {
            width: 2,
            height: 2,
            pixels: vec![
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
            ],
        };
        let small = icon.fit(1);
        assert_eq!((small.width, small.height), (1, 1));
        let [r, g, b, a] = small.pixels[0];
        assert!((r - 0.5).abs() < 1e-5 && g == 0.0 && (b - 0.5).abs() < 1e-5 && a == 1.0);
    }

    #[test]
    fn a_window_rules_icon_is_kept_apart_from_the_apps() {
        let ruled = |name: &str| WindowIcon {
            ruled: Some(name.to_owned()),
            own: None,
        };
        let key = |icon: &WindowIcon, app_id| icon_key(icon, Some(app_id), "chrome");
        let plain = key(&WindowIcon::default(), "google-chrome");
        assert_ne!(key(&ruled("chrome-ken"), "google-chrome"), plain);
        assert_ne!(
            key(&ruled("chrome-ken"), "google-chrome"),
            key(&ruled("chrome-work"), "google-chrome")
        );
        // What the window falls back on when the rule's icon isn't found is part of it.
        assert_ne!(
            key(&ruled("chrome-ken"), "google-chrome"),
            key(&ruled("chrome-ken"), "firefox")
        );
    }

    #[test]
    fn a_window_rules_icon_that_isnt_found_leaves_the_apps() {
        let request = Request {
            key: ("k".to_owned(), 32),
            icon: WindowIcon {
                ruled: Some("/nowhere/custco-test-no-such-icon.png".to_owned()),
                own: None,
            },
            app_id: None,
            process: "custco-test-no-such-app".to_owned(),
            size: 32,
        };
        let index = DesktopIndex::load(&[]);
        assert!(resolve_request(&request, &index, &[]).is_none());
    }

    #[test]
    fn async_cache_deduplicates_in_flight_lookups_and_notifies_when_loaded() {
        let dir = std::env::temp_dir().join(format!("custco-async-icons-{}", std::process::id()));
        let apps = dir.join("icons/hicolor/scalable/apps");
        std::fs::create_dir_all(&apps).unwrap();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
            <rect width="32" height="32" fill="#00ff00"/></svg>"##;
        std::fs::write(apps.join("com.example.Green.svg"), svg).unwrap();

        let (tx, rx) = channel::channel();
        let mut cache = IconCache::with_dirs(tx, vec![dir.clone()]);
        let icon = WindowIcon::default();

        // First lookup queues a background request; a second before completion deduplicates it.
        assert!(matches!(
            cache.lookup(&icon, Some("com.example.Green"), "green", 32),
            Lookup::Pending
        ));
        assert!(matches!(
            cache.lookup(&icon, Some("com.example.Green"), "green", 32),
            Lookup::Pending
        ));
        assert_eq!(cache.in_flight.len(), 1);

        let loaded = rx.recv().expect("worker replies");
        assert!(cache.finish(loaded));
        assert_eq!(cache.revision(), 1);
        assert!(matches!(
            cache.lookup(&icon, Some("com.example.Green"), "green", 32),
            Lookup::Ready(Some(loaded)) if loaded.width == 32 && loaded.height == 32
        ));

        // A missing icon finishes with None and does not bump revision.
        assert!(matches!(
            cache.lookup(&icon, Some("com.example.Missing"), "missing", 32),
            Lookup::Pending
        ));
        let missing = rx.recv().expect("worker replies");
        assert!(!cache.finish(missing));
        assert_eq!(cache.revision(), 1);
        assert!(matches!(
            cache.lookup(&icon, Some("com.example.Missing"), "missing", 32),
            Lookup::Ready(None)
        ));

        std::fs::remove_dir_all(dir).unwrap();
    }
}
