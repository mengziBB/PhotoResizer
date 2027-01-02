use super::*;

pub(super) fn paint_youth_backdrop(painter: &egui::Painter, rect: Rect) {
    let mut mesh = Mesh::default();
    let tl = Color32::from_rgb(224, 244, 255);
    let tr = Color32::from_rgb(235, 233, 255);
    let br = Color32::from_rgb(255, 229, 242);
    let bl = Color32::from_rgb(220, 248, 244);

    mesh.colored_vertex(rect.left_top(), tl);
    mesh.colored_vertex(rect.right_top(), tr);
    mesh.colored_vertex(rect.right_bottom(), br);
    mesh.colored_vertex(rect.left_bottom(), bl);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));

    let orb1 = Pos2::new(
        rect.left() + rect.width() * 0.14,
        rect.top() + rect.height() * 0.16,
    );
    let orb2 = Pos2::new(
        rect.left() + rect.width() * 0.88,
        rect.top() + rect.height() * 0.24,
    );
    let orb3 = Pos2::new(
        rect.left() + rect.width() * 0.78,
        rect.top() + rect.height() * 0.86,
    );
    let orb4 = Pos2::new(
        rect.left() + rect.width() * 0.20,
        rect.top() + rect.height() * 0.82,
    );

    painter.circle_filled(
        orb1,
        130.0,
        Color32::from_rgba_premultiplied(125, 211, 252, 55),
    );
    painter.circle_filled(
        orb2,
        115.0,
        Color32::from_rgba_premultiplied(244, 114, 182, 48),
    );
    painter.circle_filled(
        orb3,
        145.0,
        Color32::from_rgba_premultiplied(167, 139, 250, 44),
    );
    painter.circle_filled(
        orb4,
        100.0,
        Color32::from_rgba_premultiplied(110, 231, 183, 46),
    );
}

pub(super) fn glass_card(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    Frame::NONE
        .fill(GLASS_CARD)
        .stroke(Stroke::new(1.5, GLASS_BORDER))
        .corner_radius(CornerRadius::same(22))
        .inner_margin(Margin::symmetric(16, 12))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_rgba_premultiplied(120, 140, 200, 32),
        })
        .show(ui, add_contents);
}

pub(super) fn draw_count_badge(ui: &mut Ui, text: &str) {
    Frame::NONE
        .fill(Color32::from_rgb(224, 242, 254))
        .stroke(Stroke::new(1.5, Color32::from_rgb(125, 190, 240)))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .size(13.0)
                    .strong()
                    .color(Color32::from_rgb(2, 132, 199)),
            );
        });
}

/// 自定义自绘控件的统一激活判断：鼠标点击，或获得键盘焦点后按回车/空格
pub(super) fn widget_activated(ui: &Ui, resp: &egui::Response) -> bool {
    resp.clicked()
        || (resp.has_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space)))
}

pub(super) fn capsule_button(
    ui: &mut Ui,
    label: &str,
    width: f32,
    height: f32,
    accent: bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, enabled, label));
    if resp.has_focus() && enabled {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same((height / 2.0) as u8 + 2),
            Stroke::new(2.0, C_CYAN),
            StrokeKind::Outside,
        );
    }
    let painter = ui.painter();

    let (fill, stroke_col, text_col) = if !enabled {
        (
            Color32::from_rgb(235, 240, 248),
            Color32::from_rgb(195, 207, 224),
            Color32::from_rgb(148, 163, 184),
        )
    } else if accent {
        let base = if resp.hovered() {
            Color32::from_rgb(59, 130, 246)
        } else {
            C_INDIGO
        };
        (
            base,
            Color32::from_rgba_premultiplied(255, 255, 255, 210),
            Color32::WHITE,
        )
    } else {
        let base = if resp.hovered() {
            GLASS_PILL_HOVER
        } else {
            GLASS_PILL
        };
        (base, CHIP_UNSELECTED_BORDER, C_INK)
    };

    let radius = CornerRadius::same((height / 2.0) as u8);
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.5, stroke_col),
        StrokeKind::Inside,
    );
    let font_size = if height >= 40.0 { 15.5 } else { 13.0 };
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        text_col,
    );
    resp
}

pub(super) fn save_capsule_button(
    ui: &mut Ui,
    label: &str,
    width: f32,
    height: f32,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, enabled, label));
    if resp.has_focus() && enabled {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same((height / 2.0) as u8 + 2),
            Stroke::new(2.0, C_CYAN),
            StrokeKind::Outside,
        );
    }
    let painter = ui.painter();
    let radius = CornerRadius::same((height / 2.0) as u8);

    if enabled {
        let (l, r) = if resp.hovered() {
            (
                Color32::from_rgb(245, 158, 11),
                Color32::from_rgb(244, 114, 182),
            )
        } else {
            (C_AMBER, C_PINK)
        };
        paint_horizontal_gradient_pill(painter, rect, l, r, radius);
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.8, Color32::WHITE),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.0),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(rect, radius, Color32::from_rgb(233, 239, 248));
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.5, Color32::from_rgb(186, 200, 224)),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.0),
            Color32::from_rgb(138, 154, 180),
        );
    }
    resp
}

pub(super) fn preset_capsule_chip(
    ui: &mut Ui,
    spec: &PresetSpec,
    width: f32,
    height: f32,
    selected: bool,
    dirty: bool,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let a11y_label = format!("{} {}", spec.label, spec.sub_label());
    resp.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            enabled,
            selected,
            &a11y_label,
        )
    });
    if resp.has_focus() && enabled {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same((height / 2.0) as u8 + 2),
            Stroke::new(2.0, C_CYAN),
            StrokeKind::Outside,
        );
    }
    let painter = ui.painter();
    let radius = CornerRadius::same((height / 2.0) as u8);
    let title = if dirty {
        format!("{}*", spec.label)
    } else {
        spec.label.clone()
    };
    let sub = spec.sub_label();

    if selected {
        paint_horizontal_gradient_pill(painter, rect, C_CYAN, C_INDIGO, radius);
        let stroke_col = if dirty { C_AMBER } else { Color32::WHITE };
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(2.2, stroke_col),
            StrokeKind::Inside,
        );
        painter.text(
            Pos2::new(rect.center().x, rect.center().y - 7.5),
            Align2::CENTER_CENTER,
            &title,
            FontId::proportional(13.5),
            Color32::WHITE,
        );
        painter.text(
            Pos2::new(rect.center().x, rect.center().y + 9.0),
            Align2::CENTER_CENTER,
            &sub,
            FontId::proportional(10.0),
            Color32::from_rgba_premultiplied(240, 249, 255, 240),
        );
    } else {
        // 未选中态也使用清晰饱满的蓝白胶囊底色 + 1.8px 明显描边
        let fill = if resp.hovered() && enabled {
            CHIP_UNSELECTED_HOVER
        } else {
            CHIP_UNSELECTED_BG
        };
        let border = if resp.hovered() && enabled {
            C_CYAN
        } else {
            CHIP_UNSELECTED_BORDER
        };
        painter.rect_filled(rect, radius, fill);
        painter.rect_stroke(rect, radius, Stroke::new(1.8, border), StrokeKind::Inside);
        painter.text(
            Pos2::new(rect.center().x, rect.center().y - 7.5),
            Align2::CENTER_CENTER,
            &title,
            FontId::proportional(13.0),
            if enabled { C_INK } else { C_SUB },
        );
        painter.text(
            Pos2::new(rect.center().x, rect.center().y + 9.0),
            Align2::CENTER_CENTER,
            &sub,
            FontId::proportional(10.0),
            C_SUB,
        );
    }

    resp
}

pub(super) fn hero_gradient_capsule(
    ui: &mut Ui,
    label: &str,
    width: f32,
    height: f32,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, enabled, label));
    if resp.has_focus() && enabled {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same((height / 2.0) as u8 + 2),
            Stroke::new(2.0, C_CYAN),
            StrokeKind::Outside,
        );
    }
    let painter = ui.painter();
    let radius = CornerRadius::same((height / 2.0) as u8);

    let (c_left, c_right) = if !enabled {
        (
            Color32::from_rgb(148, 163, 184),
            Color32::from_rgb(191, 203, 224),
        )
    } else if resp.is_pointer_button_down_on() {
        (
            Color32::from_rgb(37, 99, 235),
            Color32::from_rgb(219, 39, 119),
        )
    } else if resp.hovered() {
        (
            Color32::from_rgb(56, 189, 248),
            Color32::from_rgb(244, 114, 182),
        )
    } else {
        (C_INDIGO, C_PINK)
    };

    paint_horizontal_gradient_pill(painter, rect, c_left, c_right, radius);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(2.0, Color32::from_rgba_premultiplied(255, 255, 255, 235)),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(15.5),
        Color32::WHITE,
    );
    resp
}

pub(super) fn paint_horizontal_gradient_pill(
    painter: &egui::Painter,
    rect: Rect,
    left: Color32,
    right: Color32,
    _radius: CornerRadius,
) {
    let r = (rect.height() * 0.5).min(rect.width() * 0.5);
    let cy = rect.center().y;
    let lx = rect.left() + r;
    let rx = rect.right() - r;

    painter.circle_filled(Pos2::new(lx, cy), r, left);
    painter.circle_filled(Pos2::new(rx, cy), r, right);

    if rx > lx {
        let mut mesh = Mesh::default();
        mesh.colored_vertex(Pos2::new(lx, rect.top()), left);
        mesh.colored_vertex(Pos2::new(rx, rect.top()), right);
        mesh.colored_vertex(Pos2::new(rx, rect.bottom()), right);
        mesh.colored_vertex(Pos2::new(lx, rect.bottom()), left);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(Shape::mesh(mesh));
    }
}

pub(super) fn pill_text_input(ui: &mut Ui, text: &mut String, width: f32, enabled: bool) -> bool {
    let mut changed = false;
    Frame::NONE
        .fill(if enabled {
            Color32::from_rgba_premultiplied(255, 255, 255, 240)
        } else {
            Color32::from_rgba_premultiplied(235, 240, 248, 175)
        })
        .stroke(Stroke::new(
            1.5,
            if enabled {
                CHIP_UNSELECTED_BORDER
            } else {
                Color32::from_rgb(203, 213, 225)
            },
        ))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            changed = ui
                .add_enabled(
                    enabled,
                    egui::TextEdit::singleline(text)
                        .desired_width(width - 24.0)
                        .frame(Frame::NONE)
                        .font(FontId::proportional(13.0))
                        .text_color(C_INK),
                )
                .changed();
        });
    changed
}

/// 整条胶囊（开关 + 文字）都可点击/键盘切换，不再只有左侧开关响应
pub(super) fn capsule_toggle_row(ui: &mut Ui, value: &mut bool, label: &str, enabled: bool) {
    let inner = Frame::NONE
        .fill(Color32::from_rgb(236, 244, 255))
        .stroke(Stroke::new(1.5, CHIP_UNSELECTED_BORDER))
        .corner_radius(CornerRadius::same(24))
        .inner_margin(Margin::symmetric(14, 9))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let desired = Vec2::new(56.0, 30.0);
                let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
                let radius = CornerRadius::same(15);
                let bg = if *value {
                    C_MINT
                } else {
                    Color32::from_rgb(180, 196, 220)
                };
                let painter = ui.painter();
                painter.rect_filled(rect, radius, bg);
                painter.rect_stroke(
                    rect,
                    radius,
                    Stroke::new(1.6, Color32::WHITE),
                    StrokeKind::Inside,
                );
                let knob_x = if *value {
                    rect.right() - 15.0
                } else {
                    rect.left() + 15.0
                };
                painter.circle_filled(Pos2::new(knob_x, rect.center().y), 11.0, Color32::WHITE);
                ui.label(RichText::new(label).size(14.5).strong().color(if enabled {
                    C_INK
                } else {
                    C_SUB
                }));
            });
        });

    let rect = inner.response.rect;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(rect, ui.scope_id().with("split_orientation_toggle"), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::accesskit::Role::CheckBox, enabled, *value, label)
    });
    if resp.has_focus() && enabled {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same(26),
            Stroke::new(2.0, C_CYAN),
            StrokeKind::Outside,
        );
    }
    if widget_activated(ui, &resp) && enabled {
        *value = !*value;
    }
}

pub(super) fn capsule_progress_bar(ui: &mut Ui, progress: f32) {
    let height = 10.0;
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let radius = CornerRadius::same(5);
    ui.painter().rect_filled(
        rect,
        radius,
        Color32::from_rgba_premultiplied(219, 234, 254, 220),
    );
    let p = progress.clamp(0.0, 1.0);
    if p > 0.0 {
        let fill_rect =
            Rect::from_min_size(rect.min, Vec2::new((rect.width() * p).max(10.0), height));
        paint_horizontal_gradient_pill(ui.painter(), fill_rect, C_CYAN, C_PINK, radius);
    }
}

pub(super) fn shorten_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars {
        return path.to_string();
    }
    let keep = (max_chars - 3) / 2;
    let head: String = chars[..keep].iter().collect();
    let tail: String = chars[chars.len() - keep..].iter().collect();
    format!("{head}...{tail}")
}
