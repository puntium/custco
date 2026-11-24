//! App icons, found the freedesktop way: an app's `.desktop` file names its icon, and icon
//! themes hold that icon at various sizes. The `.desktop` file is the one named after the app,
//! or failing that one whose `StartupWMClass` is the app, as a Flatpak's is. PNG and SVG icons are read. An SVG is drawn at the
//! size asked for, so it counts as an exact fit. Text in an SVG isn't drawn.

use std::{
    collections::BTreeSet,
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};

/// An icon's pixels, with straight (not premultiplied) alpha.
pub struct Icon {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<[f32; 4]>,
}

/// The icon for an app, `size` pixels across, trying its app ID and process name in turn.
pub fn find(app_id: Option<&str>, process: &str, size: i32) -> Option<Icon> {
    let names = icon_names(app_id, process);
    let dirs = data_dirs();
    let path = names.iter().find_map(|name| icon_path(name, size, &dirs))?;
    load(&path, size)
}

/// The icon called `name` in the icon themes, `size` pixels across.
pub fn named(name: &str, size: i32) -> Option<Icon> {
    load(&icon_path(name, size, &data_dirs())?, size)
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
fn icon_names(app_id: Option<&str>, process: &str) -> Vec<String> {
    let dirs = data_dirs();
    let mut names = Vec::new();
    let mut push = |name: String| {
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    };
    let apps: Vec<&str> = app_id.into_iter().chain([process]).collect();
    for app in &apps {
        if let Some(icon) = desktop_file_icon(app, &dirs) {
            push(icon);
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

/// The `Icon=` line of `<app>.desktop`, wherever it is, or failing that of a desktop file that
/// gives `app` as its `StartupWMClass`. That's how a file not named after its window's app ID
/// says it's that window's, like the Spotify Flatpak's `com.spotify.Client.desktop`.
fn desktop_file_icon(app: &str, dirs: &[PathBuf]) -> Option<String> {
    let named = dirs.iter().find_map(|dir| {
        let path = dir.join("applications").join(format!("{app}.desktop"));
        let contents = std::fs::read_to_string(path).ok()?;
        desktop_entry_value(&contents, "Icon")
    });
    named.or_else(|| {
        dirs.iter().find_map(|dir| {
            let entries = std::fs::read_dir(dir.join("applications")).ok()?;
            // In name order, so which file wins doesn't change from one run to the next.
            let mut paths: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "desktop"))
                .collect();
            paths.sort();
            paths.iter().find_map(|path| {
                let contents = std::fs::read_to_string(path).ok()?;
                let class = desktop_entry_value(&contents, "StartupWMClass")?;
                if !class.eq_ignore_ascii_case(app) {
                    return None;
                }
                desktop_entry_value(&contents, "Icon")
            })
        })
    })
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

        let icon = |app: &str| desktop_file_icon(app, &dirs);
        assert_eq!(icon("spotify").as_deref(), Some("com.spotify.Client"));
        assert_eq!(icon("Spotify").as_deref(), Some("com.spotify.Client"));
        assert_eq!(icon("other").as_deref(), Some("other"));
        assert_eq!(icon("absent"), None);

        // The user's own file for the class comes before the system's.
        write(
            &user,
            "mine.desktop",
            "[Desktop Entry]\nIcon=/home/me/spotify.png\nStartupWMClass=spotify\n",
        );
        assert_eq!(icon("spotify").as_deref(), Some("/home/me/spotify.png"));

        // And a file named after the app comes before either.
        write(&system, "spotify.desktop", "[Desktop Entry]\nIcon=named\n");
        assert_eq!(icon("spotify").as_deref(), Some("named"));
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
}
