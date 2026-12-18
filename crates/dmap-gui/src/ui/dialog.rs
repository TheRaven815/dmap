//! Shared in-app modal dialog shell.
//!
//! Every in-window dialog (delete confirmation, delete progress, ...) goes through
//! [`show_dialog`] so they share one look: a dimmed backdrop that blocks the rest of the UI,
//! a draggable header with an icon, title and close button, a padded body and a footer
//! strip for the action buttons.

use eframe::egui::{
    self, Align, Color32, CornerRadius, CursorIcon, Id, Layout, Margin, RichText, Sense, Shadow,
    Stroke, UiBuilder, Vec2,
};

use crate::colors::ThemePalette;
use crate::icons;

const HEADER_HEIGHT: f32 = 44.0;
const RADIUS: u8 = 8;
const PAD_X: i8 = 18;

/// Static description of a dialog.
pub struct DialogSpec<'a> {
    /// Unique id; also keys the remembered drag offset.
    pub id: &'a str,
    pub title: &'a str,
    pub icon: &'static str,
    pub icon_color: Color32,
    /// Fixed content width in points.
    pub width: f32,
    /// When true, Esc, a click on the backdrop or the header's X button request closing.
    pub closable: bool,
}

/// What happened this frame.
pub struct DialogResponse<T> {
    pub inner: T,
    /// The user pressed Esc, clicked outside the dialog or pressed the X button.
    pub close_requested: bool,
}

#[derive(Clone, Copy)]
struct DragState {
    offset: Vec2,
    last_frame: u64,
}

/// Shows a modal dialog. Use [`dialog_body`] and [`dialog_footer`] inside `content`.
pub fn show_dialog<T>(
    ctx: &egui::Context,
    palette: ThemePalette,
    spec: &DialogSpec<'_>,
    content: impl FnOnce(&mut egui::Ui) -> T,
) -> DialogResponse<T> {
    let id = Id::unique(("dmap_dialog", spec.id));
    let frame_nr = ctx.cumulative_frame_nr();

    // Forget the drag offset when the dialog was closed in between, so it reopens centered.
    let mut drag = ctx
        .data(|d| d.get_temp::<DragState>(id))
        .filter(|s| s.last_frame + 1 >= frame_nr)
        .map_or(Vec2::ZERO, |s| s.offset);

    // Keep the header reachable inside the window.
    let screen = ctx.content_rect();
    let max_x = (screen.width() * 0.5 - 60.0).max(0.0);
    let max_y = (screen.height() * 0.5 - 40.0).max(0.0);
    drag.x = drag.x.clamp(-max_x, max_x);
    drag.y = drag.y.clamp(-max_y, max_y);

    let frame = egui::Frame::NONE
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(RADIUS))
        .shadow(Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(90),
        });

    let mut close_clicked = false;
    let mut new_drag = drag;

    let modal = egui::Modal::new(id)
        .area(egui::Modal::default_area(id).anchor(egui::Align2::CENTER_CENTER, drag))
        .backdrop_color(Color32::from_black_alpha(110))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(spec.width);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

            // ── Header (drag handle) ──
            let (header_rect, header_resp) = ui.allocate_exact_size(
                Vec2::new(spec.width, HEADER_HEIGHT),
                Sense::click_and_drag(),
            );
            if header_resp.dragged() {
                new_drag += header_resp.drag_delta();
            }
            if header_resp.hovered() || header_resp.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::Move);
            }

            let inner = header_rect.shrink2(Vec2::new(f32::from(PAD_X) - 4.0, 0.0));
            ui.scope_builder(
                UiBuilder::new()
                    .max_rect(inner)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.add_space(4.0);
                    ui.label(icons::tinted_fill(spec.icon, 17.0, spec.icon_color));
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(spec.title)
                                .strong()
                                .size(14.0)
                                .color(palette.text_primary),
                        )
                        .selectable(false)
                        .truncate(),
                    );
                    if spec.closable {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let btn = ui
                                .add(
                                    egui::Button::new(icons::tinted(
                                        icons::CLOSE,
                                        14.0,
                                        palette.text_secondary,
                                    ))
                                    .frame(false)
                                    .min_size(Vec2::splat(26.0)),
                                )
                                .on_hover_text("Kapat (Esc)");
                            if btn.clicked() {
                                close_clicked = true;
                            }
                        });
                    }
                },
            );
            ui.painter().hline(
                header_rect.x_range(),
                header_rect.bottom(),
                Stroke::new(1.0, palette.border_subtle),
            );
            ui.add_space(-ui.spacing().item_spacing.y);

            content(ui)
        });

    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            DragState {
                offset: new_drag,
                last_frame: frame_nr,
            },
        );
    });
    if new_drag != drag {
        ctx.request_repaint();
    }

    let close_requested = spec.closable && (close_clicked || modal.should_close());
    DialogResponse {
        inner: modal.inner,
        close_requested,
    }
}

/// Padded body section of a dialog.
pub fn dialog_body<R>(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::NONE
        .inner_margin(Margin {
            left: PAD_X,
            right: PAD_X,
            top: 14,
            bottom: 16,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui)
        })
        .inner
}

/// Footer strip; contents are laid out right-to-left (primary action first).
pub fn dialog_footer<R>(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let top = ui.cursor().top();
    ui.painter().hline(
        ui.max_rect().x_range(),
        top,
        Stroke::new(1.0, palette.border_subtle),
    );
    egui::Frame::NONE
        .fill(palette.bg_elevated)
        .corner_radius(CornerRadius {
            nw: 0,
            ne: 0,
            sw: RADIUS,
            se: RADIUS,
        })
        .inner_margin(Margin::symmetric(PAD_X - 4, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::right_to_left(Align::Center), add_contents)
                .inner
        })
        .inner
}

/// Filled primary action button.
pub fn primary_button(text: &str, fill: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).strong().color(Color32::WHITE))
        .fill(fill)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 30.0))
}

/// Quiet secondary button.
pub fn secondary_button(text: &str, palette: ThemePalette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).color(palette.text_primary))
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 30.0))
}
