//! Первый графический менеджер Velox на GPUI.
//!
//! Это окно управления ВМ, а не встроенный видеодекодер. Экран Windows
//! пока открывается отдельным remote-viewer через локальный SPICE.

#[cfg(not(target_os = "linux"))]
compile_error!("velox-desktop поддерживает только Linux");

mod file_picker;
mod ipc;
mod native_viewer;
mod rfb;
mod vm_state;

use file_picker::MediaField;
use gpui::{
    App, Application, Bounds, Context, IntoElement, Render, Timer, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Палитра первой версии интерфейса.
const BACKGROUND: u32 = 0x10141d;
const SURFACE: u32 = 0x1b2230;
const STROKE: u32 = 0x303b4e;
const TEXT: u32 = 0xe9eff9;
const MUTED: u32 = 0x9aa9bd;
const ACCENT: u32 = 0x6da5ff;
const DANGER: u32 = 0xc6535a;

/// Открывает внешний Viewer в фоновом потоке.
fn launch_viewer(id: &str) -> Result<(), String> {
    let socket = ipc::viewer_socket(id)?;
    if !Path::new(&socket).is_absolute() {
        return Err("Демон вернул относительный SPICE-сокет".into());
    }
    Command::new("remote-viewer")
        .arg(format!("spice+unix://{socket}"))
        .stdin(Stdio::null())
        .spawn()
        .map_err(|error| format!("Не удалось открыть remote-viewer: {error}"))?;
    Ok(())
}

/// Модель окна менеджера виртуальных машин.
struct Desktop {
    machines: Vec<ipc::Machine>,
    selected: Option<String>,
    message: String,
    /// Результат последней операции показывается отдельно от подключения.
    security_result: Option<String>,
    /// Результат Windows preflight не исчезает при регулярном обновлении списка.
    preflight_report: Option<Vec<String>>,
    /// Двойное подтверждение замены UEFI NVRAM для Secure Boot.
    pending_secure_boot: Option<String>,
    /// Двойное подтверждение смены SMBIOS/MAC у старой выключенной ВМ.
    pending_hardware_enroll: Option<String>,
    /// ID ВМ, для которой пользователь подтвердит опасную остановку.
    pending_force_stop: Option<String>,
    /// Двухшаговое подтверждение удаления только записи конфигурации.
    pending_delete: Option<String>,
    /// Панель создания новой ВМ с безопасными стандартными ресурсами.
    creating: bool,
    create_vcpus: u16,
    create_memory_mib: u64,
    /// Ресурсы выбранной выключенной ВМ для редактирования.
    editing: Option<String>,
    edit_vcpus: u16,
    edit_memory_mib: u64,
    /// Выбранная конфигурация для назначения Windows-носителей.
    editing_media: Option<String>,
    media_draft: ipc::MediaPaths,
    /// Размер нового системного QCOW2 в ГиБ.
    storage_size_gib: u32,
    /// Запрещаем параллельные команды управления.
    action_busy: bool,
    /// Название активной операции для отображения в интерфейсе.
    active_operation: Option<String>,
    /// Не создаём новые запросы списка, пока предыдущий ещё выполняется.
    refreshing: bool,
}

impl Desktop {
    /// Создаёт окно, инициирует асинхронную загрузку и автообновление раз в 2 секунды.
    fn new(cx: &mut Context<Self>) -> Self {
        let desktop = Self {
            machines: Vec::new(),
            selected: None,
            message: "Подключение к Velox Daemon…".into(),
            security_result: None,
            preflight_report: None,
            pending_secure_boot: None,
            pending_hardware_enroll: None,
            pending_force_stop: None,
            pending_delete: None,
            creating: false,
            create_vcpus: 4,
            create_memory_mib: 8192,
            editing: None,
            edit_vcpus: 4,
            edit_memory_mib: 8192,
            editing_media: None,
            media_draft: ipc::MediaPaths::default(),
            storage_size_gib: 80,
            action_busy: false,
            active_operation: None,
            refreshing: false,
        };
        // Инициализируем после создания Entity: обновление через weak handle
        // не блокирует поток GPUI.
        cx.spawn(async move |this, cx| {
            if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                return;
            }
            loop {
                Timer::after(Duration::from_secs(2)).await;
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        desktop
    }

    /// Отправляет единственный запрос обновления на background executor.
    ///
    /// Если предыдущее обновление или команда ещё выполняются, запрос
    /// пропускается, чтобы медленный демон не создавал очередь запросов.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing || self.action_busy {
            return;
        }
        self.refreshing = true;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async { ipc::list() }).await;
            let _ = this.update(cx, |this, cx| {
                this.refreshing = false;
                // Команда могла начаться, пока список загружался:
                // старый снимок нельзя накладывать поверх её результата.
                if this.action_busy {
                    return;
                }
                match result {
                    Ok(machines) => {
                        if !this
                            .selected
                            .as_ref()
                            .is_some_and(|id| machines.iter().any(|vm| &vm.id == id))
                        {
                            this.selected = machines.first().map(|vm| vm.id.clone());
                        }
                        if this.pending_secure_boot.as_ref().is_some_and(|id| {
                            !machines
                                .iter()
                                .any(|vm| &vm.id == id && vm.state == "stopped")
                        }) {
                            this.pending_secure_boot = None;
                        }
                        if this.editing_media.as_ref().is_some_and(|id| {
                            !machines
                                .iter()
                                .any(|vm| &vm.id == id && vm.state == "stopped")
                        }) {
                            this.editing_media = None;
                        }
                        if this.editing.as_ref().is_some_and(|id| {
                            !machines
                                .iter()
                                .any(|vm| &vm.id == id && vm.state == "stopped")
                        }) {
                            this.editing = None;
                        }
                        if this.pending_delete.as_ref().is_some_and(|id| {
                            !machines
                                .iter()
                                .any(|vm| &vm.id == id && vm.state == "stopped")
                        }) {
                            this.pending_delete = None;
                        }
                        if this.pending_force_stop.as_ref().is_some_and(|id| {
                            !machines.iter().any(|vm| {
                                &vm.id == id && vm_state::allows("vm-force-stop", &vm.state)
                            })
                        }) {
                            this.pending_force_stop = None;
                        }
                        if this.pending_force_stop.is_none() {
                            this.message =
                                format!("Подключено к Velox Daemon · {} ВМ", machines.len());
                        }
                        if let Some(selected) = this.selected.as_ref() {
                            if let Some(vm) = machines.iter().find(|vm| &vm.id == selected) {
                                if this.security_result.as_deref() == Some("Подготовка Secure Boot завершена. Проверяем состояние в реестре демона…") {
                                    this.security_result = Some(if vm.secure_boot_enabled {
                                        "Secure Boot включён в конфигурации демона. Для подтверждения реальной загрузки проверь Windows.".into()
                                    } else {
                                        "Secure Boot не сохранился в демоне. Проверь сообщение об ошибке и повтори подготовку.".into()
                                    });
                                }
                            }
                        }
                        this.machines = machines;
                    }
                    Err(error) => {
                        this.message = error;
                        // Список сохраняем для диагностики, но его состояния
                        // больше не достоверны, поэтому команды блокируются.
                        for vm in &mut this.machines {
                            vm.state = "unavailable".into();
                        }
                        this.pending_force_stop = None;
                        this.pending_delete = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Исполняет IPC-запрос в фоне и обновляет список после ответа.
    fn action(&mut self, command: &'static str, cx: &mut Context<Self>) {
        if self.action_busy {
            return;
        }
        let Some(id) = self.selected.clone() else {
            self.message = "Выбери виртуальную машину".into();
            return;
        };
        if !self
            .machines
            .iter()
            .any(|vm| vm.id == id && vm_state::allows(command, &vm.state))
        {
            self.message = "Команда недоступна для текущего состояния ВМ".into();
            return;
        }
        self.action_busy = true;
        self.active_operation = Some(format!("Выполняется {command}: {id}"));
        self.message = format!("Отправлена команда {command} для {id}…");
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ipc::request(command, Some(&id)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(_) => this.refresh(cx),
                    Err(error) => this.message = format!("Ошибка: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Первый клик предупреждает, второй выполняет опасную операцию.
    fn request_force_stop(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(id) = self.selected.clone() else {
            self.message = "Выбери виртуальную машину".into();
            return;
        };
        let is_stopped = !self
            .machines
            .iter()
            .any(|vm| vm.id == id && vm_state::allows("vm-force-stop", &vm.state));
        if is_stopped {
            self.pending_force_stop = None;
            self.message = "Виртуальная машина не запущена или её статус недоступен".into();
            return;
        }
        if self.pending_force_stop.as_deref() == Some(id.as_str()) {
            self.pending_force_stop = None;
            self.action("vm-force-stop", cx);
        } else {
            self.pending_force_stop = Some(id.clone());
            self.message = format!(
                "ВНИМАНИЕ: аварийная остановка {id} может повредить данные. Повторно нажми красную кнопку для подтверждения."
            );
        }
    }

    /// Отменяет ожидаемую опасную операцию.
    fn cancel_force_stop(&mut self) {
        self.pending_force_stop = None;
        self.message = "Принудительная остановка отменена".into();
    }

    /// Получает путь SPICE и запускает Viewer в фоновом потоке.
    fn open_viewer(&mut self, cx: &mut Context<Self>) {
        if self.action_busy {
            return;
        }
        let Some(id) = self.selected.clone() else {
            self.message = "Выбери виртуальную машину".into();
            return;
        };
        if !self
            .machines
            .iter()
            .any(|vm| vm.id == id && vm_state::allows("vm-viewer", &vm.state))
        {
            self.message = "Viewer недоступен для текущего состояния ВМ".into();
            return;
        }
        self.action_busy = true;
        self.active_operation = Some(format!("Открывается Viewer: {id}"));
        self.message = format!("Открываю Viewer: {id}…");
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { launch_viewer(&id) }).await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                this.message = match result {
                    Ok(()) => "Viewer запущен".into(),
                    Err(error) => error,
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Подключает локальный RFB transport и открывает встроенное окно GPUI.
    fn open_native_viewer(&mut self, cx: &mut Context<Self>) {
        if self.action_busy {
            return;
        }
        let Some(id) = self.selected.clone() else {
            self.message = "Выбери виртуальную машину".into();
            return;
        };
        if !self
            .machines
            .iter()
            .any(|vm| vm.id == id && vm_state::allows("vm-viewer", &vm.state))
        {
            self.message = "Windows должна быть запущена для открытия экрана".into();
            return;
        }
        self.action_busy = true;
        self.active_operation = Some(format!("Подключение встроенного Viewer: {id}"));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let socket = ipc::native_viewer_socket(&id)?;
                    let viewer = rfb::Viewer::connect(Path::new(&socket))?;
                    Ok::<(String, rfb::Viewer), String>((id, viewer))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                this.message = match result {
                    Ok((id, viewer)) => match native_viewer::open(cx, viewer, &id) {
                        Ok(()) => format!("Нативный GPUI Viewer открыт: {id}"),
                        Err(error) => format!("Не удалось открыть окно Viewer: {error}"),
                    },
                    Err(error) => format!("Не удалось подключить VNC: {error}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Создаёт новую Windows-конфигурацию, не создавая дисков и не запуская QEMU.
    fn create_configuration(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let sequence = (1_u32..=10_000).find(|number| {
            !self
                .machines
                .iter()
                .any(|vm| vm.id == format!("windows-{number}"))
        });
        let Some(number) = sequence else {
            self.message = "Не удалось подобрать свободный ID ВМ".into();
            return;
        };
        let id = format!("windows-{number}");
        let name = format!("Windows 11 #{number}");
        let vcpus = self.create_vcpus;
        let memory_mib = self.create_memory_mib;
        self.action_busy = true;
        self.active_operation = Some("Создание конфигурации".into());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    ipc::create_windows(&id, &name, vcpus, memory_mib)?;
                    Ok::<String, String>(id)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(id) => {
                        this.selected = Some(id);
                        this.creating = false;
                        this.message =
                            "Конфигурация создана. Следующий шаг — подготовить диск, ISO и UEFI."
                                .into();
                        this.refresh(cx);
                    }
                    Err(error) => this.message = format!("Ошибка создания: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Открывает панель редактирования выбранной выключенной конфигурации.
    fn toggle_edit(&mut self) {
        let Some(id) = self.selected.as_ref() else {
            return;
        };
        if self.editing.as_ref() == Some(id) {
            self.editing = None;
            return;
        }
        if let Some(vm) = self
            .machines
            .iter()
            .find(|vm| &vm.id == id && vm.state == "stopped")
        {
            self.edit_vcpus = vm.vcpus.clamp(1, 32) as u16;
            self.edit_memory_mib = vm.memory_mib.clamp(4096, 65536);
            self.editing = Some(id.clone());
            self.pending_delete = None;
        }
    }

    /// Сохраняет новые ресурсы через IPC, оставляя предыдущие при ошибке.
    fn save_edit(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(id) = self.editing.clone() else {
            return;
        };
        if !self
            .machines
            .iter()
            .any(|vm| vm.id == id && vm.state == "stopped")
        {
            self.message = "Изменять можно только выключенную ВМ".into();
            return;
        }
        let vcpus = self.edit_vcpus;
        let memory_mib = self.edit_memory_mib;
        self.action_busy = true;
        self.active_operation = Some(format!("Сохранение параметров: {id}"));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ipc::update_resources(&id, vcpus, memory_mib) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(()) => {
                        this.editing = None;
                        this.message = "Параметры ВМ сохранены".into();
                        this.refresh(cx);
                    }
                    Err(error) => this.message = format!("Ошибка сохранения: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Меняет конфигурацию TPM только у выключенной Windows ВМ.
    fn toggle_tpm2(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(vm) = self
            .machines
            .iter()
            .find(|vm| Some(&vm.id) == self.selected.as_ref() && vm.state == "stopped")
        else {
            self.message = "TPM можно настраивать только у выключенной ВМ".into();
            return;
        };
        let id = vm.id.clone();
        let enabled = !vm.tpm2_enabled;
        self.action_busy = true;
        self.active_operation = Some(format!("Настройка TPM 2.0: {id}"));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ipc::set_tpm2(&id, enabled) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(()) => {
                        this.message = if enabled {
                            "TPM 2.0 включён для следующего запуска. Требуется установленный swtpm."
                                .into()
                        } else {
                            "TPM 2.0 выключен. Сохранённое состояние TPM не удалено.".into()
                        };
                        this.refresh(cx);
                    }
                    Err(error) => this.message = format!("Ошибка TPM: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Назначает идентификаторы старой ВМ только после двух кликов.
    fn enroll_hardware(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(vm) = self
            .machines
            .iter()
            .find(|vm| Some(&vm.id) == self.selected.as_ref())
        else {
            return;
        };
        if vm.state != "stopped" || vm.hardware_identity.is_some() {
            self.message =
                "Новые идентификаторы можно назначить только старой выключенной ВМ".into();
            return;
        }
        let id = vm.id.clone();
        if self.pending_hardware_enroll.as_deref() != Some(&id) {
            self.pending_hardware_enroll = Some(id);
            self.message = "Подтверди смену виртуального оборудования: это может изменить привязки активации Windows и не гарантирует устранения Autopilot.".into();
            cx.notify();
            return;
        }
        self.pending_hardware_enroll = None;
        self.action_busy = true;
        self.active_operation = Some("Назначение постоянных аппаратных ID".into());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ipc::enroll_hardware(&id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(()) => {
                        this.message =
                            "UUID, SMBIOS serial и MAC закреплены за ВМ для следующего запуска."
                                .into();
                        this.refresh(cx);
                    }
                    Err(error) => {
                        this.message = format!("Не удалось назначить аппаратные ID: {error}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Меняет Secure Boot с явным подтверждением создания новой NVRAM.
    fn toggle_secure_boot(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(vm) = self
            .machines
            .iter()
            .find(|vm| Some(&vm.id) == self.selected.as_ref() && vm.state == "stopped")
        else {
            self.message = "Secure Boot настраивается только у выключенной ВМ".into();
            return;
        };
        let id = vm.id.clone();
        let enabled = vm.secure_boot_enabled;
        if !enabled && self.pending_secure_boot.as_deref() != Some(&id) {
            self.pending_secure_boot = Some(id);
            self.message = "Подтверди создание НОВОЙ UEFI NVRAM с ключами Microsoft. Старую NVRAM Velox сохранит, но записи BootOrder в новой будут сброшены.".into();
            cx.notify();
            return;
        }
        self.pending_secure_boot = None;
        self.action_busy = true;
        self.active_operation = Some(if enabled {
            format!("Отключение Secure Boot: {id}")
        } else {
            format!("Подготовка Secure Boot и ключей Microsoft: {id}")
        });
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if enabled {
                        ipc::disable_secure_boot(&id)
                    } else {
                        ipc::prepare_secure_boot(&id)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(()) => {
                        this.preflight_report = None;
                        this.security_result = Some(if enabled {
                            "Secure Boot отключён; исходная OVMF-пара восстановлена.".into()
                        } else {
                            "Подготовка Secure Boot завершена. Проверяем состояние в реестре демона…".into()
                        });
                        this.refresh(cx);
                    }
                    Err(error) => {
                        this.security_result = Some(format!("Ошибка Secure Boot: {error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Проверяет доступность компонентов перед первым запуском Windows.
    fn check_windows_ready(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(id) = self.selected.clone() else {
            return;
        };
        self.action_busy = true;
        self.active_operation = Some(format!("Проверка Windows: {id}"));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ipc::windows_preflight(&id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                this.preflight_report =
                    Some(result.unwrap_or_else(|error| vec![format!("Ошибка проверки: {error}")]));
                cx.notify();
            });
        })
        .detach();
    }

    /// Показывает ранее сохранённые пути и открывает редактор носителей.
    fn toggle_media(&mut self) {
        let Some(id) = self.selected.as_ref() else {
            return;
        };
        if self.editing_media.as_ref() == Some(id) {
            self.editing_media = None;
            return;
        }
        if let Some(machine) = self
            .machines
            .iter()
            .find(|vm| &vm.id == id && vm.state == "stopped")
        {
            self.media_draft = machine.media.clone().unwrap_or_default();
            self.editing_media = Some(id.clone());
            self.editing = None;
            self.pending_delete = None;
        }
    }

    /// Меняет только съёмный CD/DVD; существующий диск и UEFI не сохраняются повторно.
    fn change_iso(&mut self, eject: bool, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(vm) = self.machines.iter().find(|vm| {
            Some(&vm.id) == self.selected.as_ref() && vm.state == "stopped" && vm.media.is_some()
        }) else {
            return;
        };
        let id = vm.id.clone();
        self.action_busy = true;
        self.active_operation = Some("Изменение CD/DVD".into());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let path = if eject {
                        Some(String::new())
                    } else {
                        file_picker::pick(MediaField::Iso)?
                    };
                    if let Some(path) = path {
                        ipc::set_iso(&id, &path)?;
                        Ok::<bool, String>(true)
                    } else {
                        Ok(false)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(true) => {
                        this.editing_media = None;
                        this.preflight_report = None;
                        this.message = "CD/DVD изменён. UEFI и TPM сохранены.".into();
                        this.refresh(cx);
                    }
                    Ok(false) => {}
                    Err(error) => this.message = format!("Ошибка CD/DVD: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Выбирает существующий файл через системный диалог, не блокируя GPUI.
    fn pick_media(&mut self, field: MediaField, cx: &mut Context<Self>) {
        if self.action_busy {
            return;
        }
        let Some(id) = self.editing_media.clone() else {
            return;
        };
        self.action_busy = true;
        self.active_operation = Some("Выбор установочного носителя".into());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { file_picker::pick(field) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                if this.editing_media.as_deref() != Some(&id) {
                    return;
                }
                match result {
                    Ok(Some(path)) => {
                        match field {
                            MediaField::Disk => this.media_draft.disk = path,
                            MediaField::Iso => this.media_draft.installer_iso = path,
                            MediaField::OvmfCode => this.media_draft.ovmf_code = path,
                            MediaField::OvmfVars => this.media_draft.ovmf_vars = path,
                        }
                        this.message =
                            "Файл выбран. Нажми «Сохранить диск и UEFI» для применения.".into();
                    }
                    Ok(None) => {}
                    Err(error) => this.message = error,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Сохраняет диск и UEFI (ISO необязателен при начальной настройке).
    fn save_media(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(id) = self.editing_media.clone() else {
            return;
        };
        if !self.media_draft.complete() {
            self.message = "Выбери диск и оба файла UEFI".into();
            return;
        }
        let mut media = self.media_draft.clone();
        if let Some(vm) = self.machines.iter().find(|vm| vm.id == id) {
            if vm.secure_boot_enabled {
                self.message = "Диск и UEFI защищены Secure Boot. ISO меняется отдельно.".into();
                return;
            }
            if let Some(saved) = &vm.media {
                media.installer_iso.clone_from(&saved.installer_iso);
            }
        }
        self.action_busy = true;
        self.active_operation = Some(format!("Подключение носителей: {id}"));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ipc::set_media(&id, &media) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(()) => {
                        this.editing_media = None;
                        this.message = "Пути носителей сохранены. Сами файлы не изменены.".into();
                        this.refresh(cx);
                    }
                    Err(error) => this.message = format!("Ошибка подключения: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Создаёт новый диск и отдельную UEFI NVRAM, не трогая старые носители.
    fn provision_storage(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(id) = self.editing_media.clone() else {
            return;
        };
        if !self.media_draft.disk.is_empty() {
            self.message = "Новый диск можно создать только когда поле QCOW2 пустое".into();
            return;
        }
        let template = self.media_draft.ovmf_vars.clone();
        if template.is_empty() {
            self.message = "Сначала выбери шаблон OVMF_VARS через кнопку выбора файла".into();
            return;
        }
        let size_gib = self.storage_size_gib;
        self.action_busy = true;
        self.active_operation = Some(format!("Создание QCOW2 и UEFI NVRAM: {id}"));
        cx.spawn(async move |this, cx| {
            let request_id = id.clone();
            let result = cx.background_spawn(async move {
                ipc::provision_storage(&request_id, size_gib, &template)
            }).await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                if this.editing_media.as_deref() != Some(&id) { return; }
                match result {
                    Ok(paths) => {
                        this.media_draft.disk = paths.disk;
                        this.media_draft.ovmf_vars = paths.ovmf_vars;
                        this.message = "Новые QCOW2 и OVMF_VARS созданы. Выбери ISO и OVMF_CODE, затем сохрани носители.".into();
                    }
                    Err(error) => this.message = format!("Ошибка создания носителей: {error}"),
                }
                cx.notify();
            });
        }).detach();
    }

    /// Создаёт кнопку выбора конкретного установочного носителя.
    fn media_button(field: MediaField, active: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(match field {
                MediaField::Disk => "pick-disk",
                MediaField::Iso => "pick-iso",
                MediaField::OvmfCode => "pick-code",
                MediaField::OvmfVars => "pick-vars",
            })
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(STROKE))
            .child(field.label())
            .when(active, |button| {
                button
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_media(field, cx);
                        cx.notify();
                    }))
            })
    }

    /// Удаляет только выключенную конфигурацию после повторного нажатия.
    fn request_delete(&mut self, cx: &mut Context<Self>) {
        if self.action_busy || self.refreshing {
            return;
        }
        let Some(id) = self.selected.clone() else {
            return;
        };
        if !self
            .machines
            .iter()
            .any(|vm| vm.id == id && vm.state == "stopped")
        {
            self.message = "Удалить можно только полностью выключенную ВМ".into();
            return;
        }
        if self.pending_delete.as_deref() != Some(&id) {
            self.pending_delete = Some(id);
            self.message = "Повторно нажми Удалить конфигурацию для подтверждения. Файлы дисков и ISO сохранятся.".into();
            return;
        }
        self.pending_delete = None;
        self.action_busy = true;
        self.active_operation = Some(format!("Удаление конфигурации: {id}"));
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ipc::delete_configuration(&id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(()) => {
                        this.selected = None;
                        this.message =
                            "Конфигурация удалена. QCOW2, ISO и UEFI-файлы не затронуты.".into();
                        this.refresh(cx);
                    }
                    Err(error) => this.message = format!("Ошибка удаления: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Создаёт интерактивную кнопку управления.
    fn action_button(
        label: &'static str,
        command: &'static str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(command)
            .px_4()
            .py_2()
            .rounded_md()
            .bg(rgb(if enabled { SURFACE } else { BACKGROUND }))
            .border_1()
            .border_color(rgb(STROKE))
            .text_color(rgb(if enabled { TEXT } else { MUTED }))
            .child(label)
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x29354a)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.action(command, cx);
                        cx.notify();
                    }))
            })
    }
}

impl Render for Desktop {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let machines = self.machines.clone();
        let selected = self.selected.clone();
        let message = self.message.clone();
        let preflight_report = self.preflight_report.clone();
        let security_result = self.security_result.clone();
        let pending_secure_boot = self.pending_secure_boot.clone();
        let pending_hardware_enroll = self.pending_hardware_enroll.clone();
        let pending_force_stop = self.pending_force_stop.clone();
        let busy = self.action_busy;
        let creating = self.creating;
        let pending_delete = self.pending_delete.clone();
        let vcpus = self.create_vcpus;
        let memory_mib = self.create_memory_mib;
        let editing = self.editing.clone();
        let edit_vcpus = self.edit_vcpus;
        let edit_memory_mib = self.edit_memory_mib;
        let editing_media = self.editing_media.clone();
        let media = self.media_draft.clone();
        let storage_size_gib = self.storage_size_gib;
        let operation = self.active_operation.clone();
        let selected_state = self
            .machines
            .iter()
            .find(|vm| Some(&vm.id) == selected.as_ref())
            .map(|vm| vm.state.clone())
            .unwrap_or_else(|| "unavailable".into());
        let selected_vm = machines
            .iter()
            .find(|vm| Some(&vm.id) == selected.as_ref())
            .cloned();
        let has_media = selected_vm.as_ref().is_some_and(|vm| vm.media.is_some());
        let firmware_locked = selected_vm
            .as_ref()
            .is_some_and(|vm| vm.secure_boot_enabled);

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
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child("Velox"),
                            )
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
                                this.refresh(cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .gap_4()
                    .p_5()
                    .child(
                        div()
                            .id("vm-sidebar")
                            .w(px(320.0))
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(div().text_color(rgb(MUTED)).child("МОИ МАШИНЫ"))
                            .child(
                                div()
                                    .id("create-vm")
                                    .p_3()
                                    .rounded_md()
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(BACKGROUND))
                                    .child(if creating {
                                        "Отмена создания"
                                    } else {
                                        "+ Новая Windows 11"
                                    })
                                    .when(!busy, |button| {
                                        button.cursor_pointer().on_click(cx.listener(
                                            |this, _, _, cx| {
                                                this.creating = !this.creating;
                                                this.pending_delete = None;
                                                cx.notify();
                                            },
                                        ))
                                    }),
                            )
                            .when(creating, |panel| {
                                panel.child(
                                    div()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .p_3()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child("Конфигурация Windows 11")
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(rgb(MUTED))
                                                .child(format!("vCPU: {vcpus}")),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .id("cpu-less")
                                                        .p_2()
                                                        .bg(rgb(SURFACE))
                                                        .child("− CPU")
                                                        .when(!busy && vcpus > 1, |b| {
                                                            b.cursor_pointer().on_click(
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.create_vcpus -= 1;
                                                                    cx.notify();
                                                                }),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .id("cpu-more")
                                                        .p_2()
                                                        .bg(rgb(SURFACE))
                                                        .child("+ CPU")
                                                        .when(!busy && vcpus < 32, |b| {
                                                            b.cursor_pointer().on_click(
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.create_vcpus += 1;
                                                                    cx.notify();
                                                                }),
                                                            )
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(rgb(MUTED))
                                                .child(format!("RAM: {} ГиБ", memory_mib / 1024)),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .id("ram-less")
                                                        .p_2()
                                                        .bg(rgb(SURFACE))
                                                        .child("− RAM")
                                                        .when(
                                                            !busy && memory_mib > 4 * 1024,
                                                            |b| {
                                                                b.cursor_pointer()
                                                                    .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.create_memory_mib -=
                                                                            1024;
                                                                        cx.notify();
                                                                    },
                                                                ))
                                                            },
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .id("ram-more")
                                                        .p_2()
                                                        .bg(rgb(SURFACE))
                                                        .child("+ RAM")
                                                        .when(
                                                            !busy && memory_mib < 64 * 1024,
                                                            |b| {
                                                                b.cursor_pointer()
                                                                    .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.create_memory_mib +=
                                                                            1024;
                                                                        cx.notify();
                                                                    },
                                                                ))
                                                            },
                                                        ),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("confirm-create")
                                                .p_3()
                                                .rounded_md()
                                                .bg(rgb(ACCENT))
                                                .text_color(rgb(BACKGROUND))
                                                .child("Создать конфигурацию")
                                                .when(!busy, |b| {
                                                    b.cursor_pointer().on_click(cx.listener(
                                                        |this, _, _, cx| {
                                                            this.create_configuration(cx);
                                                            cx.notify();
                                                        },
                                                    ))
                                                }),
                                        ),
                                )
                            })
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
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w(px(8.))
                                                    .h(px(8.))
                                                    .rounded_full()
                                                    .bg(rgb(vm_state::color(&vm.state))),
                                            )
                                            .child(
                                                div()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .child(vm.name),
                                            ),
                                    )
                                    .child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                                        "{} · {} vCPU · {} МиБ",
                                        vm_state::label(&vm.state),
                                        vm.vcpus,
                                        vm.memory_mib
                                    )))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.selected = Some(id.clone());
                                        this.pending_force_stop = None;
                                        this.pending_delete = None;
                                        this.preflight_report = None;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(
                        div()
                            .id("vm-details")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .rounded_lg()
                            .bg(rgb(SURFACE))
                            .p_5()
                            .child(div().text_xl().child(selected_vm.as_ref().map_or_else(
                                || "Выбери виртуальную машину".to_owned(),
                                |vm| vm.name.clone(),
                            )))
                            .child(div().text_color(rgb(MUTED)).child(
                                selected_vm.as_ref().map_or_else(
                                    || "Конфигурации загружаются из velox-daemon".to_owned(),
                                    |vm| format!("Состояние: {}", vm_state::label(&vm.state)),
                                ),
                            ))
                            .when_some(
                                selected_vm
                                    .as_ref()
                                    .and_then(|vm| vm.status_error.clone()),
                                |panel, error| {
                                    panel.child(
                                        div()
                                            .id("vm-qmp-warning")
                                            .w_full()
                                            .min_w(px(0.))
                                            .p_3()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgb(STROKE))
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child("QMP не отвечает. Это не означает, что Windows выключена.")
                                            .children(
                                                ipc::wrap_report_line(&error, 52)
                                                    .into_iter()
                                                    .map(|line| div().min_w(px(0.)).text_sm().child(line)),
                                            )
                                            .child("Можно попробовать открыть Viewer. Не запускай ВМ повторно и не выключай принудительно.")
                                    )
                                },
                            )
                            .child(div().text_sm().text_color(rgb(MUTED)).child(
                                selected_vm.as_ref().map_or_else(
                                    || "Нет выбранной конфигурации".to_owned(),
                                    |vm| {
                                        format!(
                                            "Ресурсы: {} vCPU · {} ГиБ RAM",
                                            vm.vcpus,
                                            vm.memory_mib as f64 / 1024.0
                                        )
                                    },
                                ),
                            ))
                            .when_some(security_result, |panel, result| {
                                panel.child(
                                    div()
                                        .id("security-result")
                                        .w_full()
                                        .min_w(px(0.))
                                        .p_3()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .text_sm()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .children(ipc::wrap_report_line(&result, 48).into_iter().map(|line| {
                                            div().min_w(px(0.)).child(line)
                                        }))
                                )
                            })
                            .when_some(preflight_report, |panel, report| {
                                panel.child(
                                    div()
                                        .id("windows-preflight-report")
                                        .w_full()
                                        .min_w(px(0.))
                                        .p_3()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .children(report.into_iter().map(|line| {
                                            div()
                                                .w_full()
                                                .min_w(px(0.))
                                                .text_sm()
                                                .child(line)
                                        }))
                                )
                            })
                            .when_some(selected_vm.clone(), |panel, vm| {
                                let legacy = vm.hardware_identity.is_none();
                                let hardware = vm.hardware_identity.clone();
                                panel.child(
                                    div()
                                        .id("vm-hardware-identity")
                                        .w_full()
                                        .min_w(px(0.))
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .p_3()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .child("Идентификаторы виртуального оборудования")
                                        .child(
                                            div().text_sm().text_color(rgb(MUTED)).child(if legacy {
                                                "Старая ВМ: Velox не задавал UUID, серийный номер и MAC; QEMU выбирал значения по умолчанию.".to_owned()
                                            } else {
                                                "Постоянные идентификаторы закреплены в реестре Velox.".to_owned()
                                            })
                                        )
                                        .when_some(hardware, |box_el, identity| {
                                            box_el
                                                .child(div().text_sm().child(format!("UUID: {}", identity.uuid)))
                                                .child(div().text_sm().child(format!("SMBIOS: {}", identity.serial)))
                                                .child(div().text_sm().child(format!("MAC: {}", identity.mac)))
                                        })
                                        .when(legacy && vm.state == "stopped", |box_el| {
                                            box_el.child(
                                                div().id("vm-enroll-hardware")
                                                    .p_2()
                                                    .bg(rgb(BACKGROUND))
                                                    .child(if pending_hardware_enroll.as_deref() == Some(vm.id.as_str()) {
                                                        "Подтвердить изменение ID этой ВМ"
                                                    } else {
                                                        "Создать постоянные ID для этой ВМ"
                                                    })
                                                    .when(!busy, |button| button.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                        this.enroll_hardware(cx);
                                                        cx.notify();
                                                    })))
                                            )
                                        })
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(
                                            "Назначение ID не удаляет корпоративную регистрацию Windows Autopilot."
                                        ))
                                )
                            })
                            .when(selected_state == "stopped" && !creating, |panel| {
                                let tpm_enabled = selected_vm.as_ref().is_some_and(|vm| vm.tpm2_enabled);
                                let secure_boot_enabled = selected_vm.as_ref().is_some_and(|vm| vm.secure_boot_enabled);
                                panel.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .p_3()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .child("Безопасность Windows 11")
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(
                                            if tpm_enabled {
                                                "TPM 2.0 включён · состояние хранится отдельно для этой ВМ"
                                            } else {
                                                "TPM 2.0 выключен · исходный профиль не менялся"
                                            }
                                        ))
                                        .child(div().id("vm-toggle-tpm2").p_2().bg(rgb(BACKGROUND))
                                            .child(if tpm_enabled { "Отключить TPM 2.0" } else { "Включить TPM 2.0" })
                                            .when(!busy, |b| b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_tpm2(cx);
                                                cx.notify();
                                            }))))
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(
                                            if secure_boot_enabled {
                                                "Secure Boot: профиль QEMU включён, ключи Microsoft подготовлены"
                                            } else {
                                                "Secure Boot выключен · нужна новая NVRAM с ключами Microsoft"
                                            }
                                        ))
                                        .child(div().id("vm-secure-boot").p_2().bg(rgb(BACKGROUND))
                                            .child(if secure_boot_enabled {
                                                "Выключить Secure Boot"
                                            } else if pending_secure_boot == selected && selected.is_some() {
                                                "Подтвердить создание новой UEFI NVRAM"
                                            } else {
                                                "Подготовить Secure Boot"
                                            })
                                            .when(!busy, |b| b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_secure_boot(cx);
                                                cx.notify();
                                            }))))
                                        .child(div().id("windows-preflight").p_2().bg(rgb(BACKGROUND))
                                            .child("Проверить готовность Windows")
                                            .when(!busy, |b| b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                this.check_windows_ready(cx);
                                                cx.notify();
                                            }))))
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(
                                            "Состояние Secure Boot необходимо проверить непосредственно в гостевой Windows."
                                        ))
                                )
                            })
                            .when(has_media && !creating, |panel| {
                                let iso = selected_vm.as_ref().and_then(|vm| vm.media.as_ref())
                                    .map(|media| media.installer_iso.clone()).unwrap_or_default();
                                let can_change = !busy && selected_state == "stopped";
                                panel.child(
                                    div().flex().flex_col().gap_2().p_3().rounded_md()
                                        .border_1().border_color(rgb(STROKE))
                                        .child("CD/DVD · сменный ISO")
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(
                                            if iso.is_empty() { "Привод пуст".into() } else { iso.clone() }
                                        ))
                                        .child(div().flex().gap_2()
                                            .child(div().id("change-optical-iso").p_2().bg(rgb(BACKGROUND))
                                                .child("Подключить ISO")
                                                .when(can_change, |b| b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                    this.change_iso(false, cx);
                                                    cx.notify();
                                                }))))
                                            .child(div().id("eject-optical-iso").p_2().bg(rgb(BACKGROUND))
                                                .child("Извлечь ISO")
                                                .when(can_change && !iso.is_empty(), |b| b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                    this.change_iso(true, cx);
                                                    cx.notify();
                                                }))))
                                        )
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(
                                            "ISO меняется независимо от Secure Boot и TPM. Сейчас — только при выключенной ВМ."
                                        ))
                                )
                            })
                            .when(selected_state == "stopped" && !creating, |panel| {
                                panel.child(
                                    div()
                                        .id("media-configuration")
                                        .p_3()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .child(if editing_media == selected && selected.is_some() {
                                            "Закрыть настройку носителей"
                                        } else {
                                            "Настроить диск и UEFI"
                                        })
                                        .when(!busy && !firmware_locked, |button| button.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_media();
                                            cx.notify();
                                        })))
                                )
                            })
                            .when(editing_media == selected && selected.is_some() && !creating && !firmware_locked, |panel| {
                                panel.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .p_3()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .child("Существующие файлы Windows")
                                        .child("Создание нового диска и персональной UEFI NVRAM")
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(format!("Размер нового QCOW2: {storage_size_gib} ГиБ")))
                                        .child(div().flex().gap_2()
                                            .child(div().id("new-disk-smaller").p_2().bg(rgb(BACKGROUND)).child("− 16 ГиБ")
                                                .when(!busy && storage_size_gib > 64, |b| b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                    this.storage_size_gib -= 16;
                                                    cx.notify();
                                                }))))
                                            .child(div().id("new-disk-larger").p_2().bg(rgb(BACKGROUND)).child("+ 16 ГиБ")
                                                .when(!busy && storage_size_gib < 512, |b| b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                    this.storage_size_gib += 16;
                                                    cx.notify();
                                                }))))
                                        )
                                        .child(div().text_sm().text_color(rgb(MUTED)).child("Чтобы создать новый диск, оставь QCOW2 пустым и выбери шаблон OVMF_VARS ниже. Существующие файлы не перезаписываются."))
                                        .child(div().id("prepare-new-storage").p_3().rounded_md()
                                            .border_1().border_color(rgb(ACCENT))
                                            .child("Создать новый QCOW2 + NVRAM")
                                            .when(!busy && media.disk.is_empty() && !media.ovmf_vars.is_empty(), |b| {
                                                b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                    this.provision_storage(cx);
                                                    cx.notify();
                                                }))
                                            })
                                        )
                                        .child("Подключить существующие файлы")

                                        .child(Self::media_button(MediaField::Disk, !busy, cx))
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(if media.disk.is_empty() { "Диск не выбран".into() } else { media.disk.clone() }))
                                        .when(!has_media, |form| form
                                            .child(Self::media_button(MediaField::Iso, !busy, cx))
                                            .child(div().text_sm().text_color(rgb(MUTED)).child(if media.installer_iso.is_empty() { "ISO необязателен".into() } else { media.installer_iso.clone() }))
                                        )
                                        .child(Self::media_button(MediaField::OvmfCode, !busy, cx))
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(if media.ovmf_code.is_empty() { "OVMF_CODE не выбран".into() } else { media.ovmf_code.clone() }))
                                        .child(Self::media_button(MediaField::OvmfVars, !busy, cx))
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(if media.ovmf_vars.is_empty() { "OVMF_VARS не выбран".into() } else { media.ovmf_vars.clone() }))
                                        .child(
                                            div()
                                                .id("save-media")
                                                .p_3()
                                                .rounded_md()
                                                .bg(rgb(if !busy && media.complete() { ACCENT } else { BACKGROUND }))
                                                .text_color(rgb(if !busy && media.complete() { BACKGROUND } else { MUTED }))
                                                .child("Сохранить диск и UEFI")
                                                .when(!busy && media.complete(), |b| {
                                                    b.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                                        this.save_media(cx);
                                                        cx.notify();
                                                    }))
                                                })
                                        )
                                        .child(div().text_sm().text_color(rgb(MUTED)).child(
                                            "Выбираются только существующие файлы. Создание дисков и UEFI NVRAM — следующий этап."
                                        ))
                                )
                            })
                            .when(selected_state == "stopped" && !creating, |panel| {
                                panel.child(
                                    div()
                                        .id("edit-vm")
                                        .p_3()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(STROKE))
                                        .child(if editing == selected && selected.is_some() {
                                            "Отмена редактирования"
                                        } else {
                                            "Настроить CPU и RAM"
                                        })
                                        .when(!busy, |b| {
                                            b.cursor_pointer().on_click(cx.listener(
                                                |this, _, _, cx| {
                                                    this.toggle_edit();
                                                    cx.notify();
                                                },
                                            ))
                                        }),
                                )
                            })
                            .when(
                                editing == selected && selected.is_some() && !creating,
                                |panel| {
                                    panel.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_3()
                                            .p_3()
                                            .border_1()
                                            .border_color(rgb(STROKE))
                                            .child(format!("vCPU: {edit_vcpus}"))
                                            .child(
                                                div()
                                                    .flex()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .id("edit-cpu-less")
                                                            .p_2()
                                                            .bg(rgb(BACKGROUND))
                                                            .child("− CPU")
                                                            .when(!busy && edit_vcpus > 1, |b| {
                                                                b.cursor_pointer().on_click(
                                                                    cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.edit_vcpus -= 1;
                                                                            cx.notify();
                                                                        },
                                                                    ),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .id("edit-cpu-more")
                                                            .p_2()
                                                            .bg(rgb(BACKGROUND))
                                                            .child("+ CPU")
                                                            .when(!busy && edit_vcpus < 32, |b| {
                                                                b.cursor_pointer().on_click(
                                                                    cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.edit_vcpus += 1;
                                                                            cx.notify();
                                                                        },
                                                                    ),
                                                                )
                                                            }),
                                                    ),
                                            )
                                            .child(format!("RAM: {} ГиБ", edit_memory_mib / 1024))
                                            .child(
                                                div()
                                                    .flex()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .id("edit-ram-less")
                                                            .p_2()
                                                            .bg(rgb(BACKGROUND))
                                                            .child("− RAM")
                                                            .when(
                                                                !busy && edit_memory_mib > 4096,
                                                                |b| {
                                                                    b.cursor_pointer()
                                                                        .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.edit_memory_mib -=
                                                                                1024;
                                                                            cx.notify();
                                                                        },
                                                                    ))
                                                                },
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .id("edit-ram-more")
                                                            .p_2()
                                                            .bg(rgb(BACKGROUND))
                                                            .child("+ RAM")
                                                            .when(
                                                                !busy && edit_memory_mib < 65536,
                                                                |b| {
                                                                    b.cursor_pointer()
                                                                        .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.edit_memory_mib +=
                                                                                1024;
                                                                            cx.notify();
                                                                        },
                                                                    ))
                                                                },
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("save-vm-resources")
                                                    .p_3()
                                                    .rounded_md()
                                                    .bg(rgb(ACCENT))
                                                    .text_color(rgb(BACKGROUND))
                                                    .child("Сохранить параметры")
                                                    .when(!busy, |b| {
                                                        b.cursor_pointer().on_click(cx.listener(
                                                            |this, _, _, cx| {
                                                                this.save_edit(cx);
                                                                cx.notify();
                                                            },
                                                        ))
                                                    }),
                                            ),
                                    )
                                },
                            )
                            .when(selected_state == "stopped" && !creating, |panel| {
                                panel.child(
                                    div()
                                        .id("delete-vm")
                                        .p_3()
                                        .rounded_md()
                                        .bg(rgb(DANGER))
                                        .text_color(rgb(0xffffff))
                                        .child(
                                            if pending_delete == selected && selected.is_some() {
                                                "Подтвердить удаление конфигурации"
                                            } else {
                                                "Удалить конфигурацию"
                                            },
                                        )
                                        .when(!busy, |b| {
                                            b.cursor_pointer().on_click(cx.listener(
                                                |this, _, _, cx| {
                                                    this.request_delete(cx);
                                                    cx.notify();
                                                },
                                            ))
                                        }),
                                )
                            })
                            .when_some(operation, |parent, operation| {
                                parent.child(
                                    div()
                                        .rounded_md()
                                        .p_3()
                                        .bg(rgb(0x263957))
                                        .text_color(rgb(ACCENT))
                                        .child(format!("● {operation}…")),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(Self::action_button(
                                        "Запустить",
                                        "vm-start",
                                        !busy && vm_state::allows("vm-start", &selected_state),
                                        cx,
                                    ))
                                    .child(Self::action_button(
                                        "Пауза",
                                        "vm-pause",
                                        !busy && vm_state::allows("vm-pause", &selected_state),
                                        cx,
                                    ))
                                    .child(Self::action_button(
                                        "Продолжить",
                                        "vm-resume",
                                        !busy && vm_state::allows("vm-resume", &selected_state),
                                        cx,
                                    ))
                                    .child(Self::action_button(
                                        "Выключить",
                                        "vm-shutdown",
                                        !busy && vm_state::allows("vm-shutdown", &selected_state),
                                        cx,
                                    )),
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
                                            .bg(rgb(
                                                if !busy
                                                    && vm_state::allows(
                                                        "vm-force-stop",
                                                        &selected_state,
                                                    )
                                                {
                                                    DANGER
                                                } else {
                                                    BACKGROUND
                                                },
                                            ))
                                            .text_color(rgb(
                                                if !busy
                                                    && vm_state::allows(
                                                        "vm-force-stop",
                                                        &selected_state,
                                                    )
                                                {
                                                    0xffffff
                                                } else {
                                                    MUTED
                                                },
                                            ))
                                            .child(
                                                if pending_force_stop.as_ref() == selected.as_ref()
                                                    && selected.is_some()
                                                {
                                                    "Подтвердить аварийную остановку"
                                                } else {
                                                    "Принудительно выключить"
                                                },
                                            )
                                            .when(
                                                !busy
                                                    && vm_state::allows(
                                                        "vm-force-stop",
                                                        &selected_state,
                                                    ),
                                                |button| {
                                                    button
                                                        .cursor_pointer()
                                                        .hover(|style| style.bg(rgb(0xa93c44)))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.request_force_stop(cx);
                                                            cx.notify();
                                                        }))
                                                },
                                            ),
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
                                    .bg(rgb(
                                        if !busy && vm_state::allows("vm-viewer", &selected_state) {
                                            ACCENT
                                        } else {
                                            BACKGROUND
                                        },
                                    ))
                                    .text_color(rgb(
                                        if !busy && vm_state::allows("vm-viewer", &selected_state) {
                                            0x10141d
                                        } else {
                                            MUTED
                                        },
                                    ))
                                    .child("Открыть в GPUI Viewer")
                                    .when(
                                        !busy && vm_state::allows("vm-viewer", &selected_state),
                                        |button| {
                                            button.cursor_pointer().on_click(cx.listener(
                                                |this, _, _, cx| {
                                                    this.open_native_viewer(cx);
                                                    cx.notify();
                                                },
                                            ))
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .id("open-external-viewer")
                                    .text_sm()
                                    .text_color(rgb(MUTED))
                                    .child("Открыть через SPICE (резервный Viewer)")
                                    .when(
                                        !busy && vm_state::allows("vm-viewer", &selected_state),
                                        |button| {
                                            button.cursor_pointer().on_click(cx.listener(
                                                |this, _, _, cx| {
                                                    this.open_viewer(cx);
                                                    cx.notify();
                                                },
                                            ))
                                        },
                                    ),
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
            |_, cx| cx.new(Desktop::new),
        ) {
            eprintln!("Не удалось открыть окно Velox: {error}");
        }
    });
}
