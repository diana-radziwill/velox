//! Первый графический менеджер Velox на GPUI.
//!
//! Это окно управления ВМ, а не встроенный видеодекодер. Экран Windows
//! пока открывается отдельным remote-viewer через локальный SPICE.

#[cfg(not(target_os = "linux"))]
compile_error!("velox-desktop поддерживает только Linux");

mod ipc;

use gpui::{
    App, Application, Bounds, Context, IntoElement, Render, Window, WindowBounds, WindowOptions,
    div, prelude::*, px, rgb, size,
};
use std::path::Path;
use std::process::{Command, Stdio};

/// Палитра первой версии интерфейса.
const BACKGROUND: u32 = 0x10141d;
const SURFACE: u32 = 0x1b2230;
const STROKE: u32 = 0x303b4e;
const TEXT: u32 = 0xe9eff9;
const MUTED: u32 = 0x9aa9bd;
const ACCENT: u32 = 0x6da5ff;
const DANGER: u32 = 0xc6535a;

/// Модель окна менеджера виртуальных машин.
struct Desktop {
    machines: Vec<ipc::Machine>,
    selected: Option<String>,
    message: String,
    /// ID виртуальной машины, для которой пользователь подтвердит опасное действие.
    pending_force_stop: Option<String>,
}

impl Desktop {
    /// Загружает начальное состояние, сохраняя ошибку подключения в интерфейсе.
    fn new() -> Self {
        let mut desktop = Self {
            machines: Vec::new(),
            selected: None,
            message: String::new(),
            pending_force_stop: None,
        };
        desktop.refresh();
        desktop
    }

    /// Получает список ВМ и их статусы через Unix IPC демона.
    fn refresh(&mut self) {
        match ipc::list() {
            Ok(machines) => {
                self.message = format!("Подключено к Velox Daemon · {} ВМ", machines.len());
                if !self
                    .selected
                    .as_ref()
                    .is_some_and(|id| machines.iter().any(|vm| &vm.id == id))
                {
                    self.selected = machines.first().map(|vm| vm.id.clone());
                }
                if self.pending_force_stop.as_ref().is_some_and(|id| {
                    !machines
                        .iter()
                        .any(|vm| &vm.id == id && vm.state != "stopped")
                }) {
                    self.pending_force_stop = None;
                }
                self.machines = machines;
            }
            Err(error) => {
                self.message = error;
                self.machines.clear();
                self.selected = None;
                self.pending_force_stop = None;
            }
        }
    }

    /// Выполняет одно действие для выбранной виртуальной машины.
    fn action(&mut self, command: &'static str) {
        let Some(id) = self.selected.clone() else {
            self.message = "Выбери виртуальную машину".into();
            return;
        };
        match ipc::request(command, Some(&id)) {
            Ok(_) => self.refresh(),
            Err(error) => self.message = format!("{id}: {error}"),
        }
    }

    /// Первый клик показывает подтверждение, второй завершает ВМ.
    ///
    /// Повторное нажатие действует только на ту же выбранную ВМ; смена
    /// выбора сбрасывает подтверждение. Это защитит от случайного клика.
    fn request_force_stop(&mut self) {
        let Some(id) = self.selected.clone() else {
            self.message = "Выбери виртуальную машину".into();
            return;
        };
        let is_stopped = self
            .machines
            .iter()
            .find(|vm| vm.id == id)
            .is_none_or(|vm| vm.state == "stopped");
        if is_stopped {
            self.pending_force_stop = None;
            self.message = "Виртуальная машина уже остановлена".into();
            return;
        }
        if self.pending_force_stop.as_deref() == Some(id.as_str()) {
            self.pending_force_stop = None;
            self.action("vm-force-stop");
        } else {
            self.pending_force_stop = Some(id.clone());
            self.message = format!(
                "ВНИМАНИЕ: аварийная остановка {id} может повредить данные. Нажми красную кнопку повторно для подтверждения."
            );
        }
    }

    /// Отменяет ожидаемую опасную операцию.
    fn cancel_force_stop(&mut self) {
        self.pending_force_stop = None;
        self.message = "Принудительная остановка отменена".into();
    }

    /// Открывает внешний SPICE-клиент без изменения жизненного цикла гостя.
    fn open_viewer(&mut self) {
        let Some(id) = self.selected.as_deref() else {
            self.message = "Выбери виртуальную машину".into();
            return;
        };
        let result = (|| {
            let socket = ipc::viewer_socket(id)?;
            if !Path::new(&socket).is_absolute() {
                return Err("Демон вернул относительный SPICE-сокет".to_owned());
            }
            Command::new("remote-viewer")
                .arg(format!("spice+unix://{socket}"))
                .stdin(Stdio::null())
                .spawn()
                .map_err(|error| format!("Не удалось открыть remote-viewer: {error}"))?;
            Ok::<(), String>(())
        })();
        self.message = match result {
            Ok(()) => format!("Открываю Viewer: {id}"),
            Err(error) => error,
        };
    }

    /// Создаёт интерактивную кнопку управления.
    fn action_button(
        label: &'static str,
        command: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(command)
            .px_4()
            .py_2()
            .rounded_md()
            .bg(rgb(SURFACE))
            .border_1()
            .border_color(rgb(STROKE))
            .text_color(rgb(TEXT))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(0x29354a)))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.action(command);
                cx.notify();
            }))
    }
}

impl Render for Desktop {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let machines = self.machines.clone();
        let selected = self.selected.clone();
        let message = self.message.clone();
        let pending_force_stop = self.pending_force_stop.clone();
        let selected_vm = machines
            .iter()
            .find(|vm| Some(&vm.id) == selected.as_ref())
            .cloned();

        div()
            .size_full()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p_5()
                    .border_b_1()
                    .border_color(rgb(STROKE))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xl().font_weight(gpui::FontWeight::BOLD).child("Velox"))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(MUTED))
                                    .child("Виртуальные машины · Linux / KVM"),
                            ),
                    )
                    .child(
                        div()
                            .id("refresh")
                            .px_4()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(0x10141d))
                            .cursor_pointer()
                            .child("Обновить")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.refresh();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .gap_4()
                    .p_5()
                    .child(
                        div()
                            .w(px(320.0))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(div().text_color(rgb(MUTED)).child("МОИ МАШИНЫ"))
                            .children(machines.into_iter().enumerate().map(|(index, vm)| {
                                let id = vm.id.clone();
                                let is_selected = selected.as_deref() == Some(id.as_str());
                                let background = if is_selected { 0x263957 } else { SURFACE };
                                div()
                                    .id(("machine", index))
                                    .rounded_lg()
                                    .p_4()
                                    .bg(rgb(background))
                                    .border_1()
                                    .border_color(rgb(if is_selected { ACCENT } else { STROKE }))
                                    .cursor_pointer()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(vm.name),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(MUTED))
                                            .child(format!(
                                                "{} · {} vCPU · {} МиБ",
                                                vm.state, vm.vcpus, vm.memory_mib
                                            )),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected = Some(id.clone());
                                        this.pending_force_stop = None;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .rounded_lg()
                            .bg(rgb(SURFACE))
                            .p_5()
                            .child(
                                div()
                                    .text_xl()
                                    .child(selected_vm.as_ref().map_or_else(
                                        || "Выбери виртуальную машину".to_owned(),
                                        |vm| vm.name.clone(),
                                    )),
                            )
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .child(selected_vm.as_ref().map_or_else(
                                        || "Конфигурации загружаются из velox-daemon".to_owned(),
                                        |vm| format!("Состояние: {}", vm.state),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(Self::action_button("Запустить", "vm-start", cx))
                                    .child(Self::action_button("Пауза", "vm-pause", cx))
                                    .child(Self::action_button("Продолжить", "vm-resume", cx))
                                    .child(Self::action_button("Выключить", "vm-shutdown", cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("force-stop")
                                            .px_4()
                                            .py_2()
                                            .rounded_md()
                                            .bg(rgb(DANGER))
                                            .text_color(rgb(0xffffff))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgb(0xa93c44)))
                                            .child(
                                                if pending_force_stop.as_ref() == selected.as_ref()
                                                    && selected.is_some()
                                                {
                                                    "Подтвердить аварийную остановку"
                                                } else {
                                                    "Принудительно выключить"
                                                },
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.request_force_stop();
                                                cx.notify();
                                            })),
                                    )
                                    .when(
                                        pending_force_stop.as_ref() == selected.as_ref()
                                            && selected.is_some(),
                                        |parent| {
                                            parent.child(
                                                div()
                                                    .id("cancel-force-stop")
                                                    .px_4()
                                                    .py_2()
                                                    .rounded_md()
                                                    .border_1()
                                                    .border_color(rgb(STROKE))
                                                    .cursor_pointer()
                                                    .child("Отмена")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.cancel_force_stop();
                                                        cx.notify();
                                                    })),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .id("open-viewer")
                                    .px_4()
                                    .py_3()
                                    .rounded_md()
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(0x10141d))
                                    .cursor_pointer()
                                    .child("Открыть экран Windows")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_viewer();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(MUTED))
                                    .child("Встроенный GPUI Viewer — следующий этап. Экран пока открывается через SPICE."),
                            ),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .border_t_1()
                    .border_color(rgb(STROKE))
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(message),
            )
    }
}

/// Открывает главное окно под Wayland (или X11 при отсутствии Wayland).
fn main() {
    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1050.), px(690.)), cx);
        if let Err(error) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                app_id: Some("velox-desktop".into()),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Desktop::new()),
        ) {
            eprintln!("Не удалось открыть окно Velox: {error}");
        }
    });
}
