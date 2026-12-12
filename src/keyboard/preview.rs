//! Живой предпросмотр ANSI-клавиатуры в настройках «Подсветка» (подписи кешируются через `canvas::Cache`).

use std::cell::Cell;

use iced::alignment;
use iced::mouse;
use iced::widget::canvas::{self, Cache, Frame, Geometry, Path, Stroke, Text};
use iced::widget::{column, container, text};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

use crate::keylight::effects::Rgb;
use crate::keylight::layout::{preview_layout, PREVIEW_UNITS_W};
use crate::{ui, Message};

pub struct KeyboardPreview {
    colors: Vec<Rgb>,
}

pub struct PreviewState {
    legend_cache: Cache,
    cached_light: Cell<bool>,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self {
            legend_cache: Cache::new(),
            cached_light: Cell::new(ui::is_light()),
        }
    }
}

impl canvas::Program<Message> for KeyboardPreview {
    type State = PreviewState;

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let theme = ui::c();

        // Корпус клавиатуры.
        let chassis = Path::rounded_rectangle(Point::ORIGIN, bounds.size(), 12.0.into());
        frame.fill(&chassis, theme.popover);
        frame.stroke(
            &chassis,
            Stroke::default().with_width(1.0).with_color(theme.control_hover),
        );

        let pad_x = 12.0;
        let pad_y = 12.0;
        let inner_w = (bounds.width - pad_x * 2.0).max(1.0);
        let inner_h = (bounds.height - pad_y * 2.0).max(1.0);
        let unit = inner_w / PREVIEW_UNITS_W;
        let row_h = inner_h / 6.0;
        let gap = (unit * 0.12).clamp(2.0, 4.0);

        for (i, key) in preview_layout().iter().enumerate() {
            let x = pad_x + key.x * unit + gap * 0.5;
            let y = pad_y + key.row as f32 * row_h + gap * 0.5;
            let w = (key.w * unit - gap).max(4.0);
            let h = (row_h - gap).max(4.0);
            let rect = Path::rounded_rectangle(Point::new(x, y), Size::new(w, h), 4.0.into());

            let rgb = self.colors.get(i).copied().unwrap_or(Rgb::BLACK);
            let lum = (rgb.r as f32 * 0.299 + rgb.g as f32 * 0.587 + rgb.b as f32 * 0.114) / 255.0;
            let max_ch = rgb.r.max(rgb.g).max(rgb.b) as f32 / 255.0;
            let strength = lum.max(max_ch * 0.65);
            let led = Color::from_rgb8(rgb.r, rgb.g, rgb.b);

            if strength > 0.02 {
                let halo = Path::rounded_rectangle(
                    Point::new(x - 1.5, y - 1.5),
                    Size::new(w + 3.0, h + 3.0),
                    5.0.into(),
                );
                frame.fill(&halo, Color { a: (strength * 0.24).min(0.34), ..led });

                let blend = (strength * 1.45).clamp(0.18, 0.88);
                let cap_bg = Color {
                    r: theme.tile.r * (1.0 - blend) + led.r * blend,
                    g: theme.tile.g * (1.0 - blend) + led.g * blend,
                    b: theme.tile.b * (1.0 - blend) + led.b * blend,
                    a: 1.0,
                };
                frame.fill(&rect, cap_bg);
                frame.stroke(
                    &rect,
                    Stroke::default()
                        .with_width(1.1)
                        .with_color(Color { a: (0.35 + strength * 0.65).min(1.0), ..led }),
                );
            } else {
                frame.fill(&rect, theme.tile);
                frame.stroke(
                    &rect,
                    Stroke::default().with_width(0.8).with_color(theme.control_hover),
                );
            }
        }

        let is_light = ui::is_light();
        if state.cached_light.get() != is_light {
            state.legend_cache.clear();
            state.cached_light.set(is_light);
        }

        let legends = state.legend_cache.draw(renderer, bounds.size(), |lframe| {
            let fg_main = if is_light {
                Color::from_rgb8(30, 30, 35)
            } else {
                Color::from_rgb8(236, 236, 242)
            };
            let fg_sub = if is_light {
                Color::from_rgb8(70, 70, 82)
            } else {
                Color::from_rgb8(185, 190, 204)
            };
            let shadow = Color {
                a: if is_light { 0.35 } else { 0.75 },
                ..if is_light { Color::WHITE } else { Color::BLACK }
            };

            for key in preview_layout() {
                let x = pad_x + key.x * unit + gap * 0.5;
                let y = pad_y + key.row as f32 * row_h + gap * 0.5;
                let w = (key.w * unit - gap).max(4.0);
                let h = (row_h - gap).max(4.0);
                if w < 12.0 {
                    continue;
                }

                if !key.en.is_empty() && !key.ru.is_empty() {
                    let pos_en = Point::new(x + 4.5, y + 3.0);
                    let pos_ru = Point::new(x + w - 4.0, y + h - 2.5);
                    lframe.fill_text(Text {
                        content: key.en.to_string(),
                        position: Point::new(pos_en.x + 0.7, pos_en.y + 0.7),
                        color: shadow,
                        size: 9.0.into(),
                        font: ui::font_medium(),
                        align_x: alignment::Horizontal::Left.into(),
                        align_y: alignment::Vertical::Top,
                        ..Text::default()
                    });
                    lframe.fill_text(Text {
                        content: key.en.to_string(),
                        position: pos_en,
                        color: fg_main,
                        size: 9.0.into(),
                        font: ui::font_medium(),
                        align_x: alignment::Horizontal::Left.into(),
                        align_y: alignment::Vertical::Top,
                        ..Text::default()
                    });
                    lframe.fill_text(Text {
                        content: key.ru.to_string(),
                        position: Point::new(pos_ru.x + 0.7, pos_ru.y + 0.7),
                        color: shadow,
                        size: 8.5.into(),
                        font: ui::font_medium(),
                        align_x: alignment::Horizontal::Right.into(),
                        align_y: alignment::Vertical::Bottom,
                        ..Text::default()
                    });
                    lframe.fill_text(Text {
                        content: key.ru.to_string(),
                        position: pos_ru,
                        color: fg_sub,
                        size: 8.5.into(),
                        font: ui::font_medium(),
                        align_x: alignment::Horizontal::Right.into(),
                        align_y: alignment::Vertical::Bottom,
                        ..Text::default()
                    });
                } else if !key.en.is_empty() {
                    let size = if key.en.chars().count() > 2 { 8.5 } else { 10.0 };
                    let pos = Point::new(x + w * 0.5, y + h * 0.5);
                    lframe.fill_text(Text {
                        content: key.en.to_string(),
                        position: Point::new(pos.x + 0.7, pos.y + 0.7),
                        color: shadow,
                        size: size.into(),
                        font: ui::font_medium(),
                        align_x: alignment::Horizontal::Center.into(),
                        align_y: alignment::Vertical::Center,
                        ..Text::default()
                    });
                    lframe.fill_text(Text {
                        content: key.en.to_string(),
                        position: pos,
                        color: fg_main,
                        size: size.into(),
                        font: ui::font_medium(),
                        align_x: alignment::Horizontal::Center.into(),
                        align_y: alignment::Vertical::Center,
                        ..Text::default()
                    });
                }
            }
        });

        vec![frame.into_geometry(), legends]
    }
}

pub fn view<'a>(colors: Vec<Rgb>, active_line: Option<String>, _enabled: bool) -> Element<'a, Message> {
    let board = iced::widget::canvas(KeyboardPreview { colors })
        .width(Length::Fill)
        .height(Length::Fixed(186.0));

    let mut box_ = column![board].spacing(8);
    if let Some(line) = active_line.filter(|s| !s.trim().is_empty()) {
        box_ = box_.push(
            container(text(line).size(13).color(ui::c().text))
                .padding([6, 12])
                .width(Length::Fill)
                .style(|_| {
                    container::Style::default()
                        .background(ui::c().control)
                        .border(iced::border::rounded(8))
                }),
        );
    }
    box_.into()
}
