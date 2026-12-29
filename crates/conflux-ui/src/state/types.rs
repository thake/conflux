use gtk4::gdk;

/// Returns `true` when a remote gallery tile represents a screen-share stream rather than a
/// participant webcam (covers primary `0x5353_0001` as well as additional concurrent SFU shares).
pub(crate) fn is_screen_share_tile(ssrc: u32, label: &str) -> bool {
    ssrc == 0x5353_0001 || label == "Screen Share" || label.ends_with("(Screen Share)")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutMode {
    Gallery,
    Speaker,
    TopStrip,
    StripLeft,
    SideBySide,
    Focus,
}

impl LayoutMode {
    pub(crate) fn label(self) -> String {
        match self {
            LayoutMode::Gallery => crate::i18n::tr("view.gallery"),
            LayoutMode::Speaker => crate::i18n::tr("view.speaker"),
            LayoutMode::TopStrip => crate::i18n::tr("view.top_strip"),
            LayoutMode::StripLeft => crate::i18n::tr("view.strip_left"),
            LayoutMode::SideBySide => crate::i18n::tr("view.side_by_side"),
            LayoutMode::Focus => crate::i18n::tr("view.focus"),
        }
    }

    pub(crate) fn as_key(self) -> &'static str {
        match self {
            LayoutMode::Gallery => "gallery",
            LayoutMode::Speaker => "speaker",
            LayoutMode::TopStrip => "top_strip",
            LayoutMode::StripLeft => "strip_left",
            LayoutMode::SideBySide => "side_by_side",
            LayoutMode::Focus => "focus",
        }
    }

    pub(crate) fn from_key(key: &str) -> Self {
        match key {
            "speaker" => LayoutMode::Speaker,
            "top_strip" => LayoutMode::TopStrip,
            "strip_left" => LayoutMode::StripLeft,
            "side_by_side" => LayoutMode::SideBySide,
            "focus" => LayoutMode::Focus,
            _ => LayoutMode::Gallery,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl PipCorner {
    pub(crate) fn as_key(self) -> &'static str {
        match self {
            PipCorner::TopLeft => "top_left",
            PipCorner::TopRight => "top_right",
            PipCorner::BottomLeft => "bottom_left",
            PipCorner::BottomRight => "bottom_right",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            "top_left" => Some(PipCorner::TopLeft),
            "top_right" => Some(PipCorner::TopRight),
            "bottom_left" => Some(PipCorner::BottomLeft),
            "bottom_right" => Some(PipCorner::BottomRight),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct RemoteTileData {
    pub(crate) ssrc: u32,
    /// Optional WebRTC SDP `mid` (set for LiveKit / BBB / CMS WebRTC tracks so the stage
    /// can report rendered tile dimensions for receive-side simulcast / Adaptive Stream).
    pub(crate) mid: Option<String>,
    pub(crate) label: String,
    pub(crate) paintable: gdk::Paintable,
}
