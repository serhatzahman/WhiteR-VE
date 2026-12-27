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
            fn handle(self) -> Handle {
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
    Box = "box",
    Boxes = "boxes",
    Calendar = "calendar",
    Camera = "camera",
    Check = "check",
    ChevronDown = "chevron-down",
    ChevronRight = "chevron-right",
    ChevronUp = "chevron-up",
    CircleCheck = "circle-check",
    CircleX = "circle-x",
    CircuitBoard = "circuit-board",
    Clock = "clock",
    Container = "container",
    Copy = "copy",
    Cpu = "cpu",
    Database = "database",
    Disc3 = "disc-3",
    Download = "download",
    ExternalLink = "external-link",
    FileKey = "file-key",
    FolderKanban = "folder-kanban",
    Gauge = "gauge",
    Globe = "globe",
    HardDrive = "hard-drive",
    History = "history",
    Info = "info",
    KeyRound = "key-round",
    Keyboard = "keyboard",
    Layers = "layers",
    LayoutDashboard = "layout-dashboard",
    Leaf = "leaf",
    Library = "library",
    LifeBuoy = "life-buoy",
    Link2Off = "link-2-off",
    ListChecks = "list-checks",
    Loader = "loader",
    Lock = "lock",
    LockOpen = "lock-open",
    LogOut = "log-out",
    Maximize = "maximize",
    MemoryStick = "memory-stick",
    Monitor = "monitor",
    Moon = "moon",
    MousePointer2 = "mouse-pointer-2",
    Network = "network",
    Palette = "palette",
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
    Sun = "sun",
    Terminal = "terminal",
    Trash2 = "trash-2",
    TriangleAlert = "triangle-alert",
    Upload = "upload",
    Usb = "usb",
    User = "user",
    Users = "users",
    Waypoints = "waypoints",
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
