//! Monochrome application icons rendered through GPUI's SVG mask pipeline.

use gpui::{App, IntoElement, RenderOnce, Rgba, Transformation, Window, prelude::*, radians, svg};

use super::theme::UiTheme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconName {
    ArrowRight,
    Bot,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Close,
    CloseCircle,
    Copy,
    Download,
    Edit,
    FloppyDisc,
    FolderOpen,
    Maximize,
    MoreHorizontal,
    Minus,
    MinusCircle,
    Plus,
    PlusCircle,
    Refresh,
    SaveAll,
    Search,
    DocumentSearch,
    Send,
    TabClose,
    TabPinOutline,
    TabPinFilled,
    Tool,
    Trash,
    Universe,
    User,
    WarningTriangle,
    WindowClose,
    WindowMaximize,
    WindowMinimize,
    WindowRestore,
    ZoomIn,
    ZoomOut,
}

/// Semantic icon sizes tied to the independent interface scale in [`UiTheme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSize {
    Small,
    Medium,
    Large,
}

// Component buttons can use the same embedded glyphs as custom surfaces.
impl gpui::assets::IconNamed for IconName {
    fn path(self) -> gpui::SharedString {
        self.path().into()
    }
}

impl IconName {
    #[cfg(test)]
    pub(crate) const ALL: &'static [Self] = &[
        Self::ArrowRight,
        Self::Bot,
        Self::Check,
        Self::ChevronDown,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::Close,
        Self::CloseCircle,
        Self::Copy,
        Self::Download,
        Self::Edit,
        Self::FloppyDisc,
        Self::FolderOpen,
        Self::Maximize,
        Self::MoreHorizontal,
        Self::Minus,
        Self::MinusCircle,
        Self::Plus,
        Self::PlusCircle,
        Self::Refresh,
        Self::SaveAll,
        Self::Search,
        Self::DocumentSearch,
        Self::Send,
        Self::TabClose,
        Self::TabPinOutline,
        Self::TabPinFilled,
        Self::Tool,
        Self::Trash,
        Self::Universe,
        Self::User,
        Self::WarningTriangle,
        Self::WindowClose,
        Self::WindowMaximize,
        Self::WindowMinimize,
        Self::WindowRestore,
        Self::ZoomIn,
        Self::ZoomOut,
    ];

    pub(crate) const fn path(self) -> &'static str {
        match self {
            Self::ArrowRight => "icons/arrow-right.svg",
            Self::Bot => "icons/bot.svg",
            Self::Download => "icons/download.svg",
            Self::Check => "icons/check.svg",
            Self::ChevronDown => "icons/chevron-down.svg",
            Self::ChevronLeft => "icons/chevron-left.svg",
            Self::ChevronRight => "icons/chevron-right.svg",
            Self::Close => "icons/close.svg",
            Self::CloseCircle => "icons/close-circle.svg",
            Self::Copy => "icons/copy.svg",
            Self::Edit => "icons/edit.svg",
            Self::FloppyDisc => "icons/floppy-disc.svg",
            Self::FolderOpen => "icons/folder-open.svg",
            Self::Maximize => "icons/maximize.svg",
            Self::MoreHorizontal => "icons/more-horizontal.svg",
            Self::Minus => "icons/minus.svg",
            Self::MinusCircle => "icons/minus-circle.svg",
            Self::Plus => "icons/plus.svg",
            Self::PlusCircle => "icons/plus-circle.svg",
            Self::Refresh => "icons/refresh.svg",
            Self::SaveAll => "icons/save-all.svg",
            Self::Search => "icons/search.svg",
            Self::DocumentSearch => "icons/document-search.svg",
            Self::Send => "icons/send.svg",
            Self::TabClose => "icons/tab-close.svg",
            Self::TabPinOutline => "icons/tab-pin-outline.svg",
            Self::TabPinFilled => "icons/tab-pin-filled.svg",
            Self::Tool => "icons/tool.svg",
            Self::Trash => "icons/trash.svg",
            Self::Universe => "icons/universe.svg",
            Self::User => "icons/user.svg",
            Self::WarningTriangle => "icons/warning-triangle.svg",
            Self::WindowClose => "icons/window-close.svg",
            Self::WindowMaximize => "icons/window-maximize.svg",
            Self::WindowMinimize => "icons/window-minimize.svg",
            Self::WindowRestore => "icons/window-restore.svg",
            Self::ZoomIn => "icons/zoom-in.svg",
            Self::ZoomOut => "icons/zoom-out.svg",
        }
    }
}

#[derive(IntoElement)]
pub struct Icon {
    name: IconName,
    size: IconSize,
    color: Rgba,
    rotation_degrees: f32,
}

impl Icon {
    pub fn new(name: IconName, size: IconSize, color: Rgba) -> Self {
        Self {
            name,
            size,
            color,
            rotation_degrees: 0.0,
        }
    }

    pub fn rotate_degrees(mut self, degrees: f32) -> Self {
        self.rotation_degrees = degrees;
        self
    }
}

impl RenderOnce for Icon {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let typography = UiTheme::get(cx).typography;
        let size = match self.size {
            IconSize::Small => typography.icon_small,
            IconSize::Medium => typography.icon_medium,
            IconSize::Large => typography.icon_large,
        };
        svg()
            .path(self.name.path())
            .with_transformation(Transformation::rotate(radians(
                self.rotation_degrees.to_radians(),
            )))
            .size(size)
            .flex_none()
            .text_color(self.color)
    }
}
