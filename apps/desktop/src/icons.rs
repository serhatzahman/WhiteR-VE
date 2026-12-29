//! Line icons of Lucide (ISC license), drawn in the color of the text next to them.

use std::sync::LazyLock;

use iced::widget::svg::{self, Handle, Svg};
use iced::{Color, Theme};

macro_rules! icons {
    ($($name:ident = $file:literal),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Icon {
            $($name),*
        }

        impl Icon {
            pub fn handle(self) -> Handle {
                match self {
                    $(Self::$name => {
                        static HANDLE: LazyLock<Handle> = LazyLock::new(|| {
                            Handle::from_memory(include_bytes!(concat!(
                                "../assets/icons/", $file, ".svg"
                            )).as_slice())
                        });
                        HANDLE.clone()
                    })*
                }
            }
        }
    };
}

icons! {
    Activity = "activity",
    Archive = "archive",
    ArchiveRestore = "archive-restore",
    ArrowRightLeft = "arrow-right-left",
    Ban = "ban",
    Bell = "bell",
    Bot = "bot",
    Boxes = "boxes",
    Calendar = "calendar",
    Camera = "camera",
    ChartLine = "chart-line",
    Check = "check",
    ChevronDown = "chevron-down",
    ChevronRight = "chevron-right",
    ChevronUp = "chevron-up",
    CircleArrowUp = "circle-arrow-up",
    CircleCheck = "circle-check",
    CircleX = "circle-x",
    CircuitBoard = "circuit-board",
    Clapperboard = "clapperboard",
    ClipboardCheck = "clipboard-check",
    ClipboardX = "clipboard-x",
    Clock = "clock",
    Cloud = "cloud",
    Container = "container",
    Copy = "copy",
    Database = "database",
    Disc3 = "disc-3",
    Download = "download",
    Ellipsis = "ellipsis",
    ExternalLink = "external-link",
    FileKey = "file-key",
    FileText = "file-text",
    FolderKanban = "folder-kanban",
    FolderOpen = "folder-open",
    Gamepad2 = "gamepad-2",
    Gauge = "gauge",
    GitBranch = "git-branch",
    Globe = "globe",
    HardDrive = "hard-drive",
    History = "history",
    House = "house",
    Images = "images",
    Info = "info",
    Keyboard = "keyboard",
    KeyRound = "key-round",
    Layers = "layers",
    LayoutDashboard = "layout-dashboard",
    Library = "library",
    LifeBuoy = "life-buoy",
    Link = "link",
    Link2Off = "link-2-off",
    ListChecks = "list-checks",
    Loader = "loader",
    Lock = "lock",
    LockOpen = "lock-open",
    LogOut = "log-out",
    Mail = "mail",
    Maximize = "maximize",
    MemoryStick = "memory-stick",
    Monitor = "monitor",
    Moon = "moon",
    MousePointer2 = "mouse-pointer-2",
    Network = "network",
    Newspaper = "newspaper",
    Pencil = "pencil",
    Play = "play",
    Plug = "plug",
    Plus = "plus",
    Power = "power",
    RefreshCw = "refresh-cw",
    RotateCcw = "rotate-ccw",
    Save = "save",
    Search = "search",
    Server = "server",
    Settings = "settings",
    Shield = "shield",
    ShieldAlert = "shield-alert",
    ShieldCheck = "shield-check",
    Store = "store",
    Sun = "sun",
    Tag = "tag",
    Terminal = "terminal",
    Trash2 = "trash-2",
    TriangleAlert = "triangle-alert",
    Upload = "upload",
    Usb = "usb",
    User = "user",
    Users = "users",
    Volume2 = "volume-2",
    VolumeX = "volume-x",
    Waypoints = "waypoints",
    Workflow = "workflow",
    Wrench = "wrench",
    X = "x",
    Zap = "zap",
}

impl Icon {
    pub fn view<'a>(self, size: f32, color: Color) -> Svg<'a, Theme> {
        Svg::new(self.handle())
            .width(size)
            .height(size)
            .style(move |_, _| svg::Style { color: Some(color) })
    }
}
