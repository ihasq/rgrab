use std::hash::Hash;

use crate::{
    capturable_content::{CapturableContentError, CapturableContentFilter},
    prelude::Point,
    util::{Rect, Size},
};

#[derive(Clone, Debug, Default)]
pub struct LinuxCapturableContentFilter;

impl LinuxCapturableContentFilter {
    pub const DEFAULT: Self = Self;
    pub const NORMAL_WINDOWS: Self = Self;
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct LinuxCapturableApplication {
    pid: i32,
    identifier: String,
    name: String,
}

impl LinuxCapturableApplication {
    pub fn identifier(&self) -> String {
        self.identifier.clone()
    }

    pub fn name(&self) -> String {
        self.name.clone()
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[derive(Clone, Debug)]
pub struct LinuxCapturableWindow {
    id: u64,
    title: String,
    rect: Rect,
    application: LinuxCapturableApplication,
    visible: bool,
}

impl LinuxCapturableWindow {
    pub fn from_impl(impl_window: Self) -> Self {
        impl_window
    }

    pub fn title(&self) -> String {
        self.title.clone()
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    pub fn application(&self) -> LinuxCapturableApplication {
        self.application.clone()
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }
}

impl PartialEq for LinuxCapturableWindow {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for LinuxCapturableWindow {}

impl Hash for LinuxCapturableWindow {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

#[derive(Clone, Debug)]
pub struct LinuxCapturableDisplay {
    id: u64,
    rect: Rect,
}

impl LinuxCapturableDisplay {
    pub fn from_impl(impl_display: Self) -> Self {
        impl_display
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }
}

impl PartialEq for LinuxCapturableDisplay {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for LinuxCapturableDisplay {}

impl Hash for LinuxCapturableDisplay {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

#[derive(Clone, Debug, Default)]
pub struct LinuxCapturableContent {
    pub(crate) windows: Vec<LinuxCapturableWindow>,
    pub(crate) displays: Vec<LinuxCapturableDisplay>,
}

impl LinuxCapturableContent {
    pub async fn new(filter: CapturableContentFilter) -> Result<Self, CapturableContentError> {
        let _ = &filter.impl_capturable_content_filter;
        Ok(Self::default())
    }
}

impl Default for LinuxCapturableWindow {
    fn default() -> Self {
        Self {
            id: 0,
            title: String::new(),
            rect: Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: Size {
                    width: 0.0,
                    height: 0.0,
                },
            },
            application: LinuxCapturableApplication::default(),
            visible: false,
        }
    }
}

impl Default for LinuxCapturableDisplay {
    fn default() -> Self {
        Self {
            id: 0,
            rect: Rect {
                origin: Point { x: 0.0, y: 0.0 },
                size: Size {
                    width: 0.0,
                    height: 0.0,
                },
            },
        }
    }
}
