use appcore::viewkit::theme::component_metrics::reading_panes as ui_size;
use appcore::viewkit::theme::SpacingTokens as UiSpacing;
use crate::model::Page;
use appcore::{
    prelude::*,
    viewkit::{typography::Typography, view::MeasureContext},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Compact,
    Regular,
    Wide,
}
#[derive(Clone, Copy)]
pub struct Layout {
    pub width: Width,
    pub bounds: Rect,
    pub sidebar: Option<Rect>,
    pub list: Option<Rect>,
    pub reader: Option<Rect>,
    pub composer: bool,
    metrics: MailboxMetrics,
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w.max(0.0), h.max(0.0))
}
#[cfg(test)]
pub const MESSAGE_ROW_HEIGHT: f32 = Theme::DEFAULT.layout.settings_description_row_height;
#[cfg(test)]
pub const STATUS_HEIGHT: f32 = Theme::DEFAULT.layout.status_bar_height;

#[derive(Clone, Copy)]
pub struct MailboxMetrics {
    title_large: f32,
    title_small: f32,
    caption: f32,
    header_spacing: f32,
    pub message_row_height: f32,
    pub status_height: f32,
    search_height: f32,
    toolbar_height: f32,
    search_gap: f32,
}

impl MailboxMetrics {
    pub fn measure(context: &MeasureContext<'_>) -> Self {
        Self::new(
            context.theme,
            context.typography,
            context.text_measurer.font_scale(),
        )
    }

    pub fn new(theme: &Theme, typography: &Typography, scale: f32) -> Self {
        let caption = typography.caption.line_height * scale;
        let body = typography.body.line_height * scale;
        let label = typography.label.line_height * scale;
        Self {
            title_large: typography.title_large.line_height * scale,
            title_small: typography.title_small.line_height * scale,
            caption,
            header_spacing: theme.spacing.small * 2.0 + theme.spacing.extra_small,
            message_row_height: (body
                + label
                + caption
                + theme.list.row_padding * 2.0
                + theme.spacing.extra_small * 2.0)
                .ceil()
                .max(theme.layout.settings_description_row_height),
            status_height: (caption + theme.spacing.medium * 2.0)
                .ceil()
                .max(theme.layout.status_bar_height),
            search_height: (body + theme.spacing.extra_small * 2.0)
                .ceil()
                .max(theme.layout.control_height),
            toolbar_height: theme.layout.top_bar_height,
            search_gap: theme.spacing.medium,
        }
    }

    fn search_offset(self, width: Width) -> f32 {
        let (title, minimum) = match width {
            Width::Compact => (self.title_large, ui_size::COMPACT_HEADER),
            Width::Regular | Width::Wide => (self.title_small, ui_size::HEADER),
        };
        (title + self.caption + self.header_spacing)
            .ceil()
            .max(minimum)
    }
}

impl Layout {
    // Local layout proposals: 280px list + 400px reader + spacing; not global design tokens.
    pub fn new(
        b: Rect,
        page: Page,
        sidebar_hidden: bool,
        sidebar_width: f32,
        list_width: f32,
        metrics: MailboxMetrics,
    ) -> Self {
        let width = if b.size.width < ui_size::SPLIT_WIDTH {
            Width::Compact
        } else if b.size.width < ui_size::WIDE_WIDTH {
            Width::Regular
        } else {
            Width::Wide
        };
        if page == Page::Compose {
            return Self {
                width,
                bounds: b,
                sidebar: None,
                list: None,
                reader: Some(b),
                composer: true,
                metrics,
            };
        }
        let content = Self::content(b, metrics.toolbar_height);
        if width == Width::Compact {
            return Self {
                width,
                bounds: b,
                sidebar: None,
                list: (page != Page::Reader).then_some(content),
                reader: (page == Page::Reader).then_some(content),
                composer: false,
                metrics,
            };
        }
        let sw = if width == Width::Wide && !sidebar_hidden {
            sidebar_width
                .clamp(ui_size::SIDEBAR_MIN, ui_size::SIDEBAR_MAX)
                .min((b.size.width - ui_size::CONTENT_MIN).max(0.0))
        } else {
            0.0
        };
        let lw = list_width
            .clamp(ui_size::LIST_MIN, ui_size::LIST_MAX)
            .min((b.size.width - sw - ui_size::DETAIL_MIN - if sw > 0.0 { 2.0 } else { 1.0 }).max(0.0));
        let list_x = b.origin.x + sw + if sw > 0.0 { 1.0 } else { 0.0 };
        let reader_x = list_x + lw + 1.0;
        Self {
            width,
            bounds: b,
            sidebar: (sw > 0.0)
                .then(|| rect(b.origin.x, content.origin.y, sw, content.size.height)),
            list: Some(rect(list_x, content.origin.y, lw, content.size.height)),
            reader: Some(rect(
                reader_x,
                content.origin.y,
                b.origin.x + b.size.width - reader_x,
                content.size.height,
            )),
            composer: false,
            metrics,
        }
    }
    pub fn content(b: Rect, top: f32) -> Rect {
        rect(
            b.origin.x,
            b.origin.y + top.min(b.size.height),
            b.size.width,
            b.size.height - top,
        )
    }
    pub fn toolbar(&self) -> Rect {
        rect(
            self.bounds.origin.x,
            self.bounds.origin.y,
            self.bounds.size.width,
            self.metrics.toolbar_height.min(self.bounds.size.height),
        )
    }
    pub fn search(&self) -> Option<Rect> {
        self.list.map(|b| {
            rect(
                b.origin.x + UiSpacing::DEFAULT.large,
                b.origin.y + self.metrics.search_offset(self.width),
                b.size.width - UiSpacing::DEFAULT.double_extra_large,
                self.metrics.search_height,
            )
        })
    }
    pub fn list_body(&self) -> Option<Rect> {
        self.list.map(|b| {
            let search_bottom = self.metrics.search_offset(self.width) + self.metrics.search_height;
            Self::content(b, search_bottom + self.metrics.search_gap)
        })
    }
    pub fn floating_compose(&self) -> Option<Rect> {
        if self.width != Width::Compact || self.list.is_none() {
            return None;
        }
        let b = self.bounds;
        Some(rect(
            b.origin.x + (b.size.width - ui_size::ACTION_INSET).max(UiSpacing::DEFAULT.small),
            b.origin.y + (b.size.height - ui_size::ACTION_BOTTOM).max(UiSpacing::DEFAULT.small),
            ui_size::ACTION_WIDTH,
            UiSpacing::DEFAULT.triple_extra_large,
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn widths_keep_readable_panes_and_compact_navigation() {
        for w in [
            320.0, 400.0, 739.0, 740.0, 900.0, 999.0, 1000.0, 1080.0, 1600.0,
        ] {
            for page in [Page::List, Page::Reader, Page::Compose] {
                let b = Rect::new(24.0, 12.0, w, 640.0);
                let theme = Theme::MATERIAL_LIGHT;
                let metrics = MailboxMetrics::new(&theme, &theme.typography, 1.0);
                let l = Layout::new(b, page, false, 240.0, 400.0, metrics);
                for r in [l.sidebar, l.list, l.reader].into_iter().flatten() {
                    assert!(
                        r.origin.x >= b.origin.x
                            && r.origin.x + r.size.width <= b.origin.x + w + 0.01
                    );
                    assert!(r.size.width > 0.0);
                }
                if page == Page::Compose {
                    assert!(l.composer && l.list.is_none());
                } else if w < 740.0 {
                    assert_eq!(l.reader.is_some(), page == Page::Reader);
                    assert_eq!(l.list.is_some(), page != Page::Reader);
                } else {
                    assert!(l.reader.unwrap().size.width >= 400.0);
                }
            }
        }
    }
}
