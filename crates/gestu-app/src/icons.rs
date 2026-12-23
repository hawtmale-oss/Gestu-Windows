//! Lucide icons for Gestu's own controls, embedded as a curated set on top of the component
//! library's default icons (a few KB, rather than the whole 1,800-icon catalog).

use std::borrow::Cow;

pub use gpui_kit::assets::IconName;
use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::component::Icon;
use gpui_kit::{AssetSource, Hsla, Pixels, SharedString, Styled};

icon_assets!(
    GestuIcons,
    [
        Activity,
        AppWindow,
        Archive,
        ArrowDown,
        ArrowDownToLine,
        ArrowLeft,
        ArrowRight,
        ArrowUp,
        AudioLines,
        Bell,
        BookOpen,
        Bookmark,
        Bot,
        Brain,
        BrainCircuit,
        Calendar,
        CalendarCheck,
        CalendarDays,
        ChartBar,
        ChartColumn,
        Check,
        ChevronDown,
        ChevronLeft,
        ChevronRight,
        ChevronUp,
        ChevronsLeft,
        ChevronsRight,
        Circle,
        CircleAlert,
        CircleCheck,
        CirclePlus,
        CircleQuestionMark,
        CircleStop,
        Clock,
        Cloud,
        Code,
        Compass,
        Copy,
        CopyCheck,
        Cpu,
        Database,
        Download,
        Ellipsis,
        EllipsisVertical,
        ExternalLink,
        Eye,
        EyeOff,
        FileCode,
        FileText,
        Flame,
        Folder,
        FolderClosed,
        FolderOpen,
        FolderPlus,
        Funnel,
        Gauge,
        GitBranch,
        Globe,
        HardDrive,
        House,
        Inbox,
        Info,
        Key,
        Layers,
        LayoutDashboard,
        LayoutGrid,
        Lightbulb,
        List,
        ListChecks,
        ListFilter,
        LoaderCircle,
        Lock,
        LockOpen,
        Mail,
        Maximize2,
        MessageCircle,
        MessageSquare,
        MessageSquarePlus,
        Mic,
        MicOff,
        Minimize2,
        Minus,
        Monitor,
        Moon,
        Palette,
        PanelLeft,
        PanelLeftClose,
        PanelLeftOpen,
        PanelRight,
        PanelRightClose,
        PanelRightOpen,
        Paperclip,
        Pause,
        Pencil,
        Pin,
        PinOff,
        Play,
        Plus,
        RefreshCw,
        RotateCcw,
        Save,
        Search,
        Send,
        Server,
        Settings,
        Settings2,
        Shield,
        ShieldAlert,
        ShieldCheck,
        SlidersHorizontal,
        Sparkles,
        Square,
        SquarePen,
        Star,
        Sun,
        SunMoon,
        Tag,
        Terminal,
        Trash,
        TrendingDown,
        TrendingUp,
        TriangleAlert,
        Undo2,
        Upload,
        User,
        Volume2,
        VolumeX,
        WandSparkles,
        Wrench,
        X,
        Zap,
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
