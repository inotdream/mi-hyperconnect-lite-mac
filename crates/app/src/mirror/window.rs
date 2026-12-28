use super::{Input, decoder};
use anyhow::Result;
use egui::{
    Align, Align2, Color32, Event, FontId, Frame, Layout, PointerButton, Pos2, Rect, RichText,
    Sense, TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use mi_core::mirror::{MouseAction, NavKey, TouchAction};
use std::{net::SocketAddrV4, thread};
use tokio::sync::{mpsc, oneshot};

const BAR: f32 = 54.0;
const INK: Color32 = Color32::from_rgb(29, 29, 31);
const STAGE: Color32 = Color32::from_rgb(19, 20, 23);

pub fn open_window(peer: SocketAddrV4) -> Result<()> {
    // A BLE endpoint may contain a synthetic address. Only a live video
    // stream establishes that this is a useful address for the window.
    let title = "手机投屏";
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([378.0, 792.0])
            .with_min_inner_size([348.0, 264.0])
            .with_resizable(true),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            crate::ui::install_light_theme_and_fonts(&cc.egui_ctx);
            Ok(Box::new(Window::new(cc.egui_ctx.clone(), peer)?))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

type Latest = Option<Result<std::sync::Arc<egui::ColorImage>, String>>;

struct Window {
    peer: SocketAddrV4,
    frames: tokio::sync::watch::Receiver<Latest>,
    controls: mpsc::UnboundedSender<Input>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
    texture: Option<TextureHandle>,
    error: Option<String>,
    pointer: Pointer,
}

impl Window {
    fn new(ctx: egui::Context, peer: SocketAddrV4) -> Result<Self> {
        let (tx, frames) = tokio::sync::watch::channel(None);
        let (controls, commands) = mpsc::unbounded_channel();
        let (stop, stopped) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("mirror-video".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?
                        .block_on(decoder::run(commands, stopped, |image| {
                            tx.send_replace(Some(Ok(std::sync::Arc::new(image))));
                            ctx.request_repaint();
                        }))
                };
                if let Err(error) = run() {
                    tx.send_replace(Some(Err(format!("{error:#}"))));
                    ctx.request_repaint();
                }
            })?;
        Ok(Self {
            peer,
            frames,
            controls,
            stop: Some(stop),
            worker: Some(worker),
            texture: None,
            error: None,
            pointer: Pointer::default(),
        })
    }

    fn update_texture(&mut self, ctx: &egui::Context) {
        // A closed watch can still contain its last (terminal) error.
        if matches!(self.frames.has_changed(), Ok(false)) || self.error.is_some() {
            return;
        }
        let update = self.frames.borrow_and_update().clone();
        match update {
            Some(Ok(image)) => {
                let size = image.size;
                if let Some(tex) = &mut self.texture {
                    tex.set(image, TextureOptions::LINEAR);
                } else {
                    ctx.send_viewport_cmd(ViewportCommand::Title(format!(
                        "手机投屏 · {}",
                        self.peer.ip()
                    )));
                    self.texture = Some(ctx.load_texture("mirror", image, TextureOptions::LINEAR));
                }
                let landscape = size[0] > size[1];
                if self.pointer.landscape != landscape {
                    self.pointer.release(&self.controls);
                    self.pointer.landscape = landscape;
                    if !ctx.input(|i| {
                        i.viewport().fullscreen.unwrap_or(false)
                            || i.viewport().maximized.unwrap_or(false)
                    }) {
                        let current = ctx.input(|i| i.screen_rect().size());
                        let rotated = Vec2::new(current.y - BAR, current.x + BAR);
                        let max = ctx.input(|i| {
                            i.viewport()
                                .monitor_size
                                .map(|size| size * 0.9)
                                .unwrap_or(rotated)
                        });
                        ctx.send_viewport_cmd(ViewportCommand::InnerSize(rotated.min(max)));
                    }
                }
            }
            Some(Err(message)) => {
                self.texture = None;
                self.error = Some(message);
            }
            None => {}
        }
    }

    fn toolbar(&self, ui: &mut egui::Ui) {
        let (text, tint, fill) = if let Some(tex) = &self.texture {
            let [w, h] = tex.size();
            (
                format!("已连接  {w} × {h}"),
                Color32::from_rgb(26, 116, 59),
                Color32::from_rgb(228, 244, 233),
            )
        } else if self.error.is_some() {
            (
                "已断开".into(),
                Color32::from_rgb(167, 57, 43),
                Color32::from_rgb(255, 232, 230),
            )
        } else {
            (
                "正在连接".into(),
                Color32::from_rgb(0, 102, 204),
                Color32::from_rgb(227, 239, 255),
            )
        };
        ui.spacing_mut().item_spacing.x = 5.0;
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add_space(10.0);
            for (label, key) in [
                ("返回", NavKey::Back),
                ("主页", NavKey::Home),
                ("多任务", NavKey::Recents),
            ] {
                let button = egui::Button::new(RichText::new(label).size(13.0).color(INK))
                    .min_size(Vec2::new(if label == "多任务" { 62.0 } else { 50.0 }, 30.0))
                    .fill(Color32::WHITE)
                    .corner_radius(8);
                if ui
                    .add_enabled(self.texture.is_some(), button)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    let _ = self.controls.send(Input::Nav(key));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                let font = FontId::proportional(11.5);
                let galley = ui.painter().layout_no_wrap(text, font, tint);
                let (pill, _) =
                    ui.allocate_exact_size(Vec2::new(galley.size().x + 31.0, 25.0), Sense::hover());
                ui.painter().rect_filled(pill, 13, fill);
                ui.painter().circle_filled(
                    Pos2::new(pill.left() + 12.0, pill.center().y),
                    3.0,
                    tint,
                );
                ui.painter().galley(
                    Pos2::new(pill.left() + 20.0, pill.center().y - galley.size().y / 2.0),
                    galley,
                    tint,
                );
            });
        });
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl eframe::App for Window {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

impl Window {
    fn draw(&mut self, ctx: &egui::Context) {
        self.update_texture(ctx);
        egui::TopBottomPanel::bottom("mirror_toolbar")
            .exact_height(BAR)
            .frame(Frame::NONE.fill(Color32::from_rgb(245, 245, 247)))
            .show(ctx, |ui| self.toolbar(ui));
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(STAGE))
            .show(ctx, |ui| {
                let area = ui.max_rect();
                if let Some(tex) = &self.texture {
                    let video = fit(area, tex.size_vec2());
                    ui.painter().image(
                        tex.id(),
                        video,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)),
                        Color32::WHITE,
                    );
                    ctx.input(|input| {
                        for event in &input.events {
                            self.pointer.event(event, video, &self.controls);
                        }
                    });
                } else if let Some(message) = &self.error {
                    crate::ui::centered_caption(
                        ui,
                        area.center(),
                        (area.width() - 48.).min(480.),
                        message,
                        16.,
                        Color32::WHITE,
                    );
                } else {
                    egui::Spinner::new()
                        .size(26.0)
                        .color(Color32::WHITE)
                        .paint_at(
                            ui,
                            Rect::from_center_size(
                                area.center() - Vec2::new(0., 15.),
                                Vec2::splat(26.0),
                            ),
                        );
                    ui.painter().text(
                        area.center() + Vec2::new(0., 20.),
                        Align2::CENTER_CENTER,
                        "请在手机上确认投屏",
                        FontId::proportional(14.),
                        Color32::from_gray(210),
                    );
                }
            });
    }
}

fn fit(area: Rect, size: Vec2) -> Rect {
    let scale = (area.width() / size.x).min(area.height() / size.y);
    Rect::from_center_size(area.center(), size * scale)
}

#[derive(Default)]
struct Pointer {
    landscape: bool,
    position: Option<Pos2>,
    pressed: Option<(f32, f32)>,
}

impl Pointer {
    fn release(&mut self, tx: &mpsc::UnboundedSender<Input>) {
        if let Some((x, y)) = self.pressed.take() {
            let _ = tx.send(Input::Touch(TouchAction::Up, x, y));
        }
    }

    fn event(&mut self, event: &Event, rect: Rect, tx: &mpsc::UnboundedSender<Input>) {
        let norm = |p: Pos2| {
            (
                ((p.x - rect.left()) / rect.width()).clamp(0., 1.),
                ((p.y - rect.top()) / rect.height()).clamp(0., 1.),
            )
        };
        match *event {
            Event::PointerButton {
                button: PointerButton::Primary,
                pressed,
                pos,
                ..
            } => {
                self.position = Some(pos);
                let (x, y) = norm(pos);
                if pressed && rect.contains(pos) && self.pressed.is_none() {
                    self.pressed = Some((x, y));
                    let _ = tx.send(Input::Touch(TouchAction::Down, x, y));
                } else if !pressed && self.pressed.is_some() {
                    self.pressed = Some((x, y));
                    self.release(tx);
                }
            }
            Event::PointerMoved(pos) => {
                self.position = Some(pos);
                if self.pressed.is_some() {
                    let (x, y) = norm(pos);
                    self.pressed = Some((x, y));
                    let _ = tx.send(Input::Touch(TouchAction::Move, x, y));
                }
            }
            Event::WindowFocused(false) | Event::PointerGone => {
                self.position = None;
                self.release(tx);
            }
            Event::MouseWheel { delta, .. } if self.pressed.is_none() && delta != Vec2::ZERO => {
                if let Some(pos) = self.position.filter(|p| rect.contains(*p)) {
                    let action = if delta.y.abs() >= delta.x.abs() {
                        if delta.y > 0. {
                            MouseAction::WheelForward
                        } else {
                            MouseAction::WheelBackward
                        }
                    } else if delta.x > 0. {
                        MouseAction::WheelLeft
                    } else {
                        MouseAction::WheelRight
                    };
                    let (x, y) = norm(pos);
                    let _ = tx.send(Input::Scroll(action, x, y));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_sends_navigation_at_minimum_window_width() {
        let ctx = egui::Context::default();
        let (tx, frames) = tokio::sync::watch::channel(None);
        let (controls, mut commands) = mpsc::unbounded_channel();
        let mut window = Window {
            peer: "127.0.0.1:1".parse().unwrap(),
            frames,
            controls,
            stop: None,
            worker: None,
            texture: None,
            error: None,
            pointer: Pointer::default(),
        };
        tx.send_replace(Some(Ok(std::sync::Arc::new(egui::ColorImage::new(
            [40, 80],
            INK,
        )))));
        let mut draw = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(348., 400.))),
                    events,
                    ..Default::default()
                },
                |ctx| window.draw(ctx),
            );
        };
        draw(vec![]);
        for (x, key) in [
            (35., NavKey::Back),
            (90., NavKey::Home),
            (150., NavKey::Recents),
        ] {
            let pos = Pos2::new(x, 400. - BAR / 2.);
            for pressed in [true, false] {
                draw(vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]);
            }
            assert_eq!(commands.try_recv().unwrap(), Input::Nav(key));
        }
    }

    #[test]
    fn letterbox_and_primary_drag_emit_one_complete_gesture() {
        let video = fit(
            Rect::from_min_size(Pos2::ZERO, Vec2::splat(400.)),
            Vec2::new(320., 640.),
        );
        assert_eq!(
            video,
            Rect::from_min_max(Pos2::new(100., 0.), Pos2::new(300., 400.))
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut pointer = Pointer::default();
        let button = |x, y, pressed| Event::PointerButton {
            pos: Pos2::new(x, y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for event in [
            button(50., 30., true),
            button(200., 30., false),
            button(200., 120., true),
            Event::PointerMoved(Pos2::new(250., 200.)),
            button(330., 450., false),
            Event::PointerMoved(Pos2::new(200., 200.)),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0., 1.),
                modifiers: Default::default(),
            },
            button(100., 0., true),
            Event::WindowFocused(false),
            button(200., 300., false),
        ] {
            pointer.event(&event, video, &tx);
        }
        for expected in [
            Input::Touch(TouchAction::Down, 0.5, 0.3),
            Input::Touch(TouchAction::Move, 0.75, 0.5),
            Input::Touch(TouchAction::Up, 1., 1.),
            Input::Scroll(MouseAction::WheelForward, 0.5, 0.5),
            Input::Touch(TouchAction::Down, 0., 0.),
            Input::Touch(TouchAction::Up, 0., 0.),
        ] {
            assert_eq!(rx.try_recv().unwrap(), expected);
        }
        assert!(rx.try_recv().is_err());
    }
}
