//! Компактная оболочка Desktop. Состояние и IPC остаются в Desktop.
pub(crate) mod capture;
mod preferences;
mod settings;
pub(crate) mod theme;

use crate::{Desktop, ipc, vm_state};
use gpui::{Context, IntoElement, MouseMoveEvent, Render, Window, div, prelude::*, px, rgb};
use theme::*;

const SIDEBAR: f32 = 250.0;
const TITLE: f32 = 30.0;
const TOOLBAR: f32 = 34.0;
const TABS: f32 = 30.0;
const STATUS: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Overview,
    Settings,
    Viewer,
    Diagnostics,
    Preferences,
}

/// Точное действие кнопок зависит от последнего подтверждённого состояния QMP.
fn power(state: &str) -> (&'static str, &'static str, u32) {
    if state == "stopped" {
        ("start", "vm-start", GREEN)
    } else {
        ("stop", "vm-shutdown", RED)
    }
}

fn pause(state: &str) -> (&'static str, &'static str, u32) {
    if state == "suspended" {
        ("wake", "vm-resume", CYAN)
    } else if matches!(state, "paused" | "prelaunch") {
        ("resume", "vm-resume", CYAN)
    } else {
        ("pause", "vm-pause", AMBER)
    }
}

impl Desktop {
    /// Переключает рабочую область и сбрасывает незавершённые подтверждения.
    fn page(&mut self, page: Page) {
        self.page = page;
        self.creating = false;
        self.iso_menu = false;
        self.pending_force_stop = None;
        self.pending_delete = None;
        self.pending_secure_boot = None;
        self.pending_hardware_enroll = None;
    }

    /// Панель команд: прозрачные кнопки, семантический цвет рамки/текста.
    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let vm = self
            .machines
            .iter()
            .find(|vm| Some(&vm.id) == self.selected.as_ref());
        let state = vm.map_or("unknown", |vm| vm.state.as_str());
        let busy = self.action_busy || self.refreshing;
        let (power_label, power_command, power_color) = power(state);
        let (pause_label, pause_command, pause_color) = pause(state);
        let confirming = self.selected.is_some() && self.pending_force_stop == self.selected;
        let iso_color = if vm
            .and_then(|vm| vm.media.as_ref())
            .is_some_and(|m| !m.installer_iso.is_empty())
        {
            CYAN
        } else {
            TEXT
        };
        div()
            .h(px(TOOLBAR))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .border_b_1()
            .border_color(rgb(STROKE))
            .overflow_hidden()
            .child(button(
                "create",
                "create",
                CYAN,
                !busy,
                cx,
                |this, _, _, cx| {
                    this.page(Page::Settings);
                    this.creating = true;
                    cx.notify();
                },
            ))
            .child(button(
                "power",
                power_label,
                power_color,
                !busy && vm_state::allows(power_command, state),
                cx,
                move |this, _, _, cx| {
                    this.action(power_command, cx);
                    cx.notify();
                },
            ))
            .child(button(
                "pause-resume",
                pause_label,
                pause_color,
                !busy && vm_state::allows(pause_command, state),
                cx,
                move |this, _, _, cx| {
                    this.action(pause_command, cx);
                    cx.notify();
                },
            ))
            .child(button(
                "force-stop",
                if confirming {
                    "confirm stop"
                } else {
                    "force stop"
                },
                RED,
                !busy && vm_state::allows("vm-force-stop", state),
                cx,
                |this, _, _, cx| {
                    this.request_force_stop(cx);
                    cx.notify();
                },
            ))
            .when(confirming, |row| {
                row.child(button(
                    "cancel-force",
                    "cancel",
                    TEXT,
                    !busy,
                    cx,
                    |this, _, _, cx| {
                        this.cancel_force_stop();
                        cx.notify();
                    },
                ))
            })
            .child(button(
                "iso-menu",
                "iso ▾",
                iso_color,
                !busy && vm.and_then(|vm| vm.media.as_ref()).is_some(),
                cx,
                |this, _, _, cx| {
                    this.iso_menu = !this.iso_menu;
                    // Меню находится в рабочей области, не поверх захваченного экрана.
                    if this.iso_menu {
                        this.page = Page::Overview;
                        this.creating = false;
                    }
                    cx.notify();
                },
            ))
            .child(button(
                "toolbar-viewer",
                "viewer",
                CYAN,
                !busy && vm_state::allows("vm-viewer", state),
                cx,
                |this, _, _, cx| {
                    this.open_embedded(cx);
                    cx.notify();
                },
            ))
            .child(div().flex_1())
            .child(button(
                "preferences",
                "preferences",
                if self.page == Page::Preferences {
                    CYAN
                } else {
                    MUTED
                },
                !busy,
                cx,
                |this, _, _, cx| {
                    this.open_preferences(cx);
                    cx.notify();
                },
            ))
            .child(button(
                "refresh",
                "refresh",
                MUTED,
                !busy,
                cx,
                |this, _, _, cx| this.refresh(cx),
            ))
    }

    /// Список машин: компактные строки без карточек и крупных отступов.
    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected.clone();
        let busy = self.action_busy;
        div()
            .id("vm-sidebar")
            .w(px(SIDEBAR))
            .flex_shrink_0()
            .min_h(px(0.))
            .overflow_y_scroll()
            .border_r_1()
            .border_color(rgb(STROKE))
            .flex()
            .flex_col()
            .children(
                self.machines
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(index, vm)| {
                        let id = vm.id.clone();
                        let active = selected.as_deref() == Some(id.as_str());
                        div()
                            .id(("vm", index))
                            .h(px(53.))
                            .flex_shrink_0()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(rgb(STROKE))
                            .bg(rgb(if active { SELECTED } else { BACKGROUND }))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(6.))
                                            .h(px(6.))
                                            .rounded_full()
                                            .bg(rgb(vm_state::color(&vm.state))),
                                    )
                                    .child(div().text_size(px(13.)).child(vm.name)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "{} · {} vCPU · {} MiB",
                                        vm_state::label(&vm.state),
                                        vm.vcpus,
                                        vm.memory_mib
                                    )),
                            )
                            .when(!busy, |row| {
                                row.cursor_pointer()
                                    .hover(|s| s.bg(rgb(SELECTED)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.selected.as_deref() != Some(id.as_str()) {
                                            if this.selected.as_ref() != Some(&id) {
                                                this.clipboard = None;
                                            }
                                            this.selected = Some(id.clone());
                                            this.page(Page::Overview);
                                            this.editing = None;
                                            this.editing_media = None;
                                            this.preflight_report = None;
                                            this.security_result = None;
                                        }
                                        cx.notify();
                                    }))
                            })
                    }),
            )
    }

    /// Список доступных ISO: текущий, недавно выбранные и образы других ВМ.
    fn optical_menu(&self, vm: &ipc::Machine, cx: &mut Context<Self>) -> impl IntoElement {
        let current = vm
            .media
            .as_ref()
            .map(|m| m.installer_iso.clone())
            .unwrap_or_default();
        let enabled = !self.action_busy && !self.refreshing && vm.state == "stopped";
        let mut images = self.recent_iso.clone();
        for other in &self.machines {
            if let Some(media) = &other.media
                && !media.installer_iso.is_empty()
                && !images.contains(&media.installer_iso)
            {
                images.push(media.installer_iso.clone());
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(rgb(STROKE))
            .child(div().text_color(rgb(CYAN)).child("CD/DVD · ISO library"))
            .child(detail(
                "mounted",
                if current.is_empty() {
                    "none".into()
                } else {
                    current.clone()
                },
            ))
            .child(button(
                "iso-none",
                "none / eject",
                TEXT,
                enabled && !current.is_empty(),
                cx,
                |this, _, _, cx| this.change_iso(Some(String::new()), cx),
            ))
            .children(images.into_iter().enumerate().map(|(index, path)| {
                let caption = if path == current {
                    format!("✓ {path}")
                } else {
                    path.clone()
                };
                button(
                    ("iso-image", index),
                    caption,
                    TEXT,
                    enabled && path != current,
                    cx,
                    move |this, _, _, cx| this.change_iso(Some(path.clone()), cx),
                )
            }))
            .child(button(
                "iso-add",
                "+ add image...",
                CYAN,
                enabled,
                cx,
                |this, _, _, cx| this.change_iso(None, cx),
            ))
            .when(!enabled, |menu| {
                menu.child(
                    div()
                        .text_color(rgb(MUTED))
                        .child("Изменение ISO доступно после выключения ВМ."),
                )
            })
    }

    /// Сводка без управляющих операций, включая подтверждённое состояние агента.
    fn overview(&self, vm: &ipc::Machine, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_size(px(16.)).child(vm.name.clone()))
            .child(detail("id", vm.id.clone()))
            .child(detail(
                "state",
                format!("{} ({})", vm_state::label(&vm.state), vm.state),
            ))
            .child(detail(
                "cpu / ram",
                format!("{} vCPU / {} MiB", vm.vcpus, vm.memory_mib),
            ))
            .child(detail(
                "disk",
                vm.media
                    .as_ref()
                    .map(|m| m.disk.clone())
                    .unwrap_or_else(|| "none".into()),
            ))
            .child(detail(
                "iso",
                vm.media
                    .as_ref()
                    .map(|m| m.installer_iso.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "none".into()),
            ))
            .child(detail(
                "secure boot",
                if vm.secure_boot_enabled { "on" } else { "off" },
            ))
            .child(detail(
                "TPM 2.0",
                if vm.tpm2_enabled { "on" } else { "off" },
            ))
            .child(detail("guest agent", vm.guest_status.clone()))
            .child(detail("session agent", vm.session_status.clone()))
            .when(self.iso_menu, |p| p.child(self.optical_menu(vm, cx)))
    }

    /// Снимает захват и освобождает GPU при уходе из Viewer.
    fn reconcile_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keep = self.embedded.as_ref().is_some_and(|(id, viewer)| {
            !viewer.read(cx).is_disconnected()
                && self.page == Page::Viewer
                && self.selected.as_ref() == Some(id)
                && self
                    .machines
                    .iter()
                    .any(|vm| &vm.id == id && vm_state::allows("vm-viewer", &vm.state))
        });
        if !keep && let Some((_, viewer)) = self.embedded.take() {
            viewer.update(cx, |viewer, _| viewer.close_embedded(window));
            if self.page == Page::Viewer {
                self.page = Page::Overview;
                self.message = "Viewer отключён. Для повторного подключения нажми viewer.".into();
            }
        }
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reconcile_viewer(window, cx);
        let vm = self
            .machines
            .iter()
            .find(|vm| Some(&vm.id) == self.selected.as_ref())
            .cloned();
        let size = window.viewport_size();
        let fullscreen_viewer = window.is_fullscreen() && self.embedded.is_some();
        let region = if fullscreen_viewer {
            (
                0.0,
                0.0,
                f32::from(size.width),
                (f32::from(size.height) - STATUS).max(1.0),
            )
        } else {
            (
                SIDEBAR,
                TITLE + TOOLBAR + TABS,
                (f32::from(size.width) - SIDEBAR).max(1.0),
                (f32::from(size.height) - TITLE - TOOLBAR - TABS - STATUS).max(1.0),
            )
        };
        let embedded = self.embedded.as_ref().map(|(_, view)| view.clone());
        if let Some(view) = &embedded {
            view.update(cx, |viewer, cx| viewer.set_region(region, cx));
        }
        let capture_indicator = embedded
            .as_ref()
            .map(|viewer| viewer.read(cx).capture_indicator());
        let page = self.page;
        let busy = self.action_busy;
        let can_view = vm
            .as_ref()
            .is_some_and(|v| vm_state::allows("vm-viewer", &v.state));
        div()
            .size_full()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .font_family("JetBrains Mono")
            .text_size(px(13.))
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if let Some((_, viewer)) = &this.embedded {
                    viewer.update(cx, |viewer, cx| {
                        viewer.parent_pointer(
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        )
                    });
                }
            }))
            .when(!fullscreen_viewer, |root| {
                root.child(
                    div()
                        .h(px(TITLE))
                        .flex_shrink_0()
                        .px_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(rgb(STROKE))
                        .child("VELOX / VMs")
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child("Linux · KVM"),
                        ),
                )
                .child(self.toolbar(cx))
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .when(!fullscreen_viewer, |row| row.child(self.sidebar(cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .flex()
                            .flex_col()
                            .when(!fullscreen_viewer, |panel| {
                                panel.child(
                                    div()
                                        .h(px(TABS))
                                        .flex_shrink_0()
                                        .px_2()
                                        .gap_2()
                                        .flex()
                                        .items_center()
                                        .border_b_1()
                                        .border_color(rgb(STROKE))
                                        .child(button(
                                            "tab-overview",
                                            "overview",
                                            if page == Page::Overview { CYAN } else { MUTED },
                                            !busy,
                                            cx,
                                            |this, _, _, cx| {
                                                this.page(Page::Overview);
                                                cx.notify();
                                            },
                                        ))
                                        .child(button(
                                            "tab-viewer",
                                            "viewer",
                                            if page == Page::Viewer { CYAN } else { MUTED },
                                            !busy && can_view,
                                            cx,
                                            |this, _, _, cx| {
                                                this.open_embedded(cx);
                                                cx.notify();
                                            },
                                        ))
                                        .child(button(
                                            "tab-settings",
                                            "settings",
                                            if page == Page::Settings { CYAN } else { MUTED },
                                            !busy && vm.is_some(),
                                            cx,
                                            |this, _, _, cx| {
                                                this.page(Page::Settings);
                                                cx.notify();
                                            },
                                        ))
                                        .child(button(
                                            "tab-diagnostics",
                                            "diagnostics",
                                            if page == Page::Diagnostics {
                                                CYAN
                                            } else {
                                                MUTED
                                            },
                                            !busy && vm.is_some(),
                                            cx,
                                            |this, _, _, cx| {
                                                this.page(Page::Diagnostics);
                                                cx.notify();
                                            },
                                        )),
                                )
                            })
                            .when_some(embedded, |p, view| p.child(view))
                            .when(self.embedded.is_none(), |p| {
                                p.child(
                                    div()
                                        .id("workspace")
                                        .flex_1()
                                        .min_h(px(0.))
                                        .overflow_y_scroll()
                                        .p_3()
                                        .when(self.creating, |p| p.child(self.creation(cx)))
                                        .when(!self.creating, |p| {
                                            if page == Page::Preferences {
                                                p.child(self.preferences_panel(cx))
                                            } else if let Some(vm) = &vm {
                                                match page {
                                                    Page::Overview => {
                                                        p.child(self.overview(vm, cx))
                                                    }
                                                    Page::Settings => {
                                                        p.child(self.settings(vm, cx))
                                                    }
                                                    Page::Diagnostics => {
                                                        p.child(self.diagnostics(vm, cx))
                                                    }
                                                    Page::Viewer => p.child("Подключение Viewer…"),
                                                    Page::Preferences => unreachable!(),
                                                }
                                            } else {
                                                p.child(
                                                    "Выбери виртуальную машину или нажми create.",
                                                )
                                            }
                                        }),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .h(px(STATUS))
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(rgb(STROKE))
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .overflow_hidden()
                    .gap_3()
                    .child(
                        div().flex_1().min_w(px(0.)).overflow_hidden().child(
                            self.active_operation
                                .as_ref()
                                .map_or_else(|| self.message.clone(), |op| format!("{op}…")),
                        ),
                    )
                    .when_some(capture_indicator, |bar, indicator| bar.child(indicator)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn toolbar_uses_state_specific_commands() {
        assert_eq!(power("stopped").1, "vm-start");
        assert_eq!(power("running").1, "vm-shutdown");
        assert_eq!(pause("prelaunch").1, "vm-resume");
        assert_eq!(pause("paused").1, "vm-resume");
        assert_eq!(pause("suspended"), ("wake", "vm-resume", CYAN));
        assert_eq!(pause("running").1, "vm-pause");
        assert!(!vm_state::allows(power("unavailable").1, "unavailable"));
    }
}
