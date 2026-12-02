//! Lucide icons for Gestu's own controls, embedded as a curated set on top of the component
//! library's default icons (a few KB, rather than the whole 1,800-icon catalog).

use std::borrow::Cow;

use gpui_kit::assets::{Assets, IconName, icon_assets};
use gpui_kit::component::Icon;
use gpui_kit::{AssetSource, Hsla, Pixels, SharedString, Styled};

icon_assets!(
    GestuIcons,
    [
        ArrowUp, AudioLines, Brain, BrainCircuit, Check, ChevronDown, ChevronRight, ChevronUp,
        CircleStop, Cloud, Copy, Cpu, Ellipsis, FolderOpen, FolderPlus, Gauge, GitBranch, Globe,
        HardDrive, Lightbulb, LoaderCircle, Lock, LockOpen, ArrowDown, ArrowDownToLine, MessageSquarePlus, Mic, MicOff, Monitor, Moon,
        PanelLeft, Paperclip, Pencil, Plus, RefreshCw, Search, Settings2, ShieldCheck, Sparkles,
        Square, SquarePen, Sun, Volume2, X, Zap,
    ]
);

/// The app's asset source: Gestu's curated icons, falling back to the component defaults.
#[derive(Clone, Copy, Debug, Default)]
pub struct GestuAssets;

impl AssetSource for GestuAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = GestuIcons.load(path)? {
            return Ok(Some(bytes));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut all = GestuIcons.list(path)?;
        all.extend(Assets.list(path)?);
        all.sort();
        all.dedup();
        Ok(all)
    }
}

/// A Lucide glyph at `size` in `color`.
pub fn icon(name: IconName, size: Pixels, color: Hsla) -> Icon {
    Icon::new(name).size(size).text_color(color)
}
