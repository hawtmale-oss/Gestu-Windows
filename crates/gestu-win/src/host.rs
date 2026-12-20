use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowGeometry {
    pub const MIN_WIDTH: f32 = 340.0;
    pub const MIN_HEIGHT: f32 = 320.0;
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            x: 120.0,
            y: 80.0,
            width: 1180.0,
            height: 780.0,
        }
    }
}

pub struct WindowsHost;

impl WindowsHost {
    /// Resolves `%LOCALAPPDATA%\Gestu Data` unless `GESTU_HOME` env override is set.
    /// When using the default folder and `%LOCALAPPDATA%\Gestu Data` does not yet exist
    /// while legacy `%LOCALAPPDATA%\Gestu` does, performs a one-time directory copy/migration.
    pub fn data_dir() -> PathBuf {
        // An explicitly built preview owns its profile beside the executable.
        // Never migrate or fall back to a personal installation from this build.
        if cfg!(feature = "portable-preview") && !cfg!(feature = "project-lab") {
            let exe = std::env::current_exe().expect("Cannot locate the portable preview");
            let dir = exe.with_file_name("Preview Data");
            let _ = fs::create_dir_all(&dir);
            return dir;
        }
        if !cfg!(feature = "project-lab")
            && let Ok(override_dir) = std::env::var("GESTU_HOME")
            && !override_dir.trim().is_empty()
        {
            let p = PathBuf::from(override_dir.trim());
            let _ = fs::create_dir_all(&p);
            return p;
        }

        let local = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);

        // Never migrate a personal profile into the separately distributed lab.
        if cfg!(feature = "project-lab") {
            let lab = local.join("Gestu Project Manager").join("Desktop Lab");
            let _ = fs::create_dir_all(&lab);
            return lab;
        }
        let target = local.join("Gestu Data");
        let legacy = local.join("Gestu");
        if !target.exists() && legacy.is_dir() {
            let _ = copy_dir_recursive(&legacy, &target);
        }
        let _ = fs::create_dir_all(&target);
        target
    }

    pub fn db_path(data_dir: &Path) -> PathBuf {
        data_dir.join("conversations.db")
    }

    pub fn secure_dir(data_dir: &Path) -> PathBuf {
        let dir = data_dir.join("secure");
        let _ = fs::create_dir_all(&dir);
        dir
    }

    pub fn properties_path(data_dir: &Path) -> PathBuf {
        data_dir.join("desktop.properties")
    }

    pub fn load_window_geometry(data_dir: &Path) -> WindowGeometry {
        let path = Self::properties_path(data_dir);
        let Ok(raw) = fs::read_to_string(path) else {
            return WindowGeometry::default();
        };
        let map = parse_properties(&raw);
        let def = WindowGeometry::default();
        let x = map
            .get("window.x")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(def.x);
        let y = map
            .get("window.y")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(def.y);
        let w = map
            .get("window.width")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(def.width)
            .clamp(WindowGeometry::MIN_WIDTH, 3840.0);
        let h = map
            .get("window.height")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(def.height)
            .clamp(WindowGeometry::MIN_HEIGHT, 2160.0);
        WindowGeometry {
            x,
            y,
            width: w,
            height: h,
        }
    }

    pub fn save_window_geometry(data_dir: &Path, geom: WindowGeometry) {
        let path = Self::properties_path(data_dir);
        let mut map = fs::read_to_string(&path)
            .map(|r| parse_properties(&r))
            .unwrap_or_default();
        map.insert("window.x".into(), format!("{:.0}", geom.x));
        map.insert("window.y".into(), format!("{:.0}", geom.y));
        map.insert(
            "window.width".into(),
            format!("{:.0}", geom.width.clamp(WindowGeometry::MIN_WIDTH, 3840.0)),
        );
        map.insert(
            "window.height".into(),
            format!(
                "{:.0}",
                geom.height.clamp(WindowGeometry::MIN_HEIGHT, 2160.0)
            ),
        );

        let mut out = String::new();
        for (k, v) in map {
            out.push_str(&format!("{k}={v}\n"));
        }
        let _ = fs::write(path, out);
    }
}

fn parse_properties(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}
