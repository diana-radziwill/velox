//! Формы настройки и диагностики, используют существующие проверенные IPC-операции.
use super::theme::*;
use crate::{Desktop, file_picker::MediaField, ipc};
use gpui::{Context, IntoElement, div, prelude::*, px, rgb};

impl Desktop {
    /// Создание конфигурации в правой рабочей области.
    pub(super) fn creation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !self.action_busy && !self.refreshing;
        section("Create Windows VM")
            .child(detail("vCPU", self.create_vcpus.to_string()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(
                        "new-cpu-minus",
                        "− CPU",
                        TEXT,
                        enabled && self.create_vcpus > 1,
                        cx,
                        |this, _, _, cx| {
                            this.create_vcpus -= 1;
                            cx.notify();
                        },
                    ))
                    .child(button(
                        "new-cpu-plus",
                        "+ CPU",
                        TEXT,
                        enabled && self.create_vcpus < 32,
                        cx,
                        |this, _, _, cx| {
                            this.create_vcpus += 1;
                            cx.notify();
                        },
                    )),
            )
            .child(detail("RAM", format!("{} MiB", self.create_memory_mib)))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(
                        "new-ram-minus",
                        "− RAM",
                        TEXT,
                        enabled && self.create_memory_mib > 4096,
                        cx,
                        |this, _, _, cx| {
                            this.create_memory_mib -= 1024;
                            cx.notify();
                        },
                    ))
                    .child(button(
                        "new-ram-plus",
                        "+ RAM",
                        TEXT,
                        enabled && self.create_memory_mib < 65536,
                        cx,
                        |this, _, _, cx| {
                            this.create_memory_mib += 1024;
                            cx.notify();
                        },
                    )),
            )
            .child(button(
                "create-confirm",
                "create configuration",
                GREEN,
                enabled,
                cx,
                |this, _, _, cx| this.create_configuration(cx),
            ))
            .child(button(
                "create-cancel",
                "cancel",
                MUTED,
                enabled,
                cx,
                |this, _, _, cx| {
                    this.creating = false;
                    cx.notify();
                },
            ))
    }

    /// Настройки ресурсов, безопасности и носителей раздельны.
    pub(super) fn settings(&self, vm: &ipc::Machine, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !self.action_busy && !self.refreshing && vm.state == "stopped";
        let editing = self.editing.as_ref() == Some(&vm.id);
        let media_edit = self.editing_media.as_ref() == Some(&vm.id);
        let media = self.media_draft.clone();
        let locked = vm.secure_boot_enabled;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(15.))
                    .child(format!("Settings / {}", vm.name)),
            )
            .when(!enabled, |p| {
                p.child(
                    div()
                        .text_color(rgb(MUTED))
                        .child("Изменение оборудования доступно после выключения ВМ."),
                )
            })
            .child(
                section("Integration")
                    .child(detail("guest agent", vm.guest_status.clone()))
                    .child(detail("session agent", vm.session_status.clone()))
                    .child(detail(
                        "clipboard",
                        self.clipboard
                            .as_ref()
                            .filter(|bridge| bridge.vm_id == vm.id)
                            .map(|bridge| bridge.status())
                            .unwrap_or_else(|| "off".into()),
                    ))
                    .child(button(
                        "clipboard-toggle",
                        if self.clipboard.is_some() {
                            "disable clipboard"
                        } else {
                            "enable clipboard"
                        },
                        if self.clipboard.is_some() {
                            AMBER
                        } else {
                            CYAN
                        },
                        self.clipboard.is_some()
                            || (vm.state == "running"
                                && vm.session_status.starts_with("connected")
                                && vm.guest_status.contains("+clip1")),
                        cx,
                        |this, _, _, cx| this.toggle_clipboard(cx),
                    ))
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child("Text only · 8 KiB · current VM · off on exit"),
                    )
                    .child(detail(
                        "display",
                        if vm.guest_status.contains("+display1")
                            && vm.session_status.starts_with("connected")
                        {
                            "available"
                        } else {
                            "Guest Tools update / session required"
                        },
                    ))
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child("Display modes in Viewer · Layout not available yet"),
                    ),
            )
            .child(
                section("Graphics")
                    .child(detail(
                        "GPU",
                        vm.video
                            .map_or("unknown / update daemon", ipc::VideoModel::label),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                "gpu-std",
                                "Standard VGA",
                                if vm.video == Some(ipc::VideoModel::Standard) {
                                    CYAN
                                } else {
                                    TEXT
                                },
                                enabled && vm.video == Some(ipc::VideoModel::Virtio),
                                cx,
                                |this, _, _, cx| this.set_video(ipc::VideoModel::Standard, cx),
                            ))
                            .child(button(
                                "gpu-virtio",
                                "VirtIO GPU",
                                if vm.video == Some(ipc::VideoModel::Virtio) {
                                    CYAN
                                } else {
                                    TEXT
                                },
                                enabled && vm.video == Some(ipc::VideoModel::Standard),
                                cx,
                                |this, _, _, cx| this.set_video(ipc::VideoModel::Virtio, cx),
                            )),
                    )
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child("VirtIO: install signed viogpudo before switching. 2D only."),
                    ),
            )
            .child(
                section("CPU / RAM")
                    .child(detail("vCPU", vm.vcpus.to_string()))
                    .child(detail("RAM", format!("{} MiB", vm.memory_mib)))
                    .child(button(
                        "edit-resources",
                        if editing { "cancel" } else { "edit resources" },
                        CYAN,
                        enabled,
                        cx,
                        |this, _, _, cx| {
                            this.toggle_edit();
                            cx.notify();
                        },
                    ))
                    .when(editing, |p| {
                        p.child(detail("vCPU", self.edit_vcpus.to_string()))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button(
                                        "cpu-minus",
                                        "− CPU",
                                        TEXT,
                                        enabled && self.edit_vcpus > 1,
                                        cx,
                                        |this, _, _, cx| {
                                            this.edit_vcpus -= 1;
                                            cx.notify();
                                        },
                                    ))
                                    .child(button(
                                        "cpu-plus",
                                        "+ CPU",
                                        TEXT,
                                        enabled && self.edit_vcpus < 32,
                                        cx,
                                        |this, _, _, cx| {
                                            this.edit_vcpus += 1;
                                            cx.notify();
                                        },
                                    )),
                            )
                            .child(detail("RAM", format!("{} MiB", self.edit_memory_mib)))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button(
                                        "ram-minus",
                                        "− RAM",
                                        TEXT,
                                        enabled && self.edit_memory_mib > 4096,
                                        cx,
                                        |this, _, _, cx| {
                                            this.edit_memory_mib -= 1024;
                                            cx.notify();
                                        },
                                    ))
                                    .child(button(
                                        "ram-plus",
                                        "+ RAM",
                                        TEXT,
                                        enabled && self.edit_memory_mib < 65536,
                                        cx,
                                        |this, _, _, cx| {
                                            this.edit_memory_mib += 1024;
                                            cx.notify();
                                        },
                                    )),
                            )
                            .child(button(
                                "save-resources",
                                "save resources",
                                GREEN,
                                enabled,
                                cx,
                                |this, _, _, cx| this.save_edit(cx),
                            ))
                    }),
            )
            .child(
                section("Storage / UEFI")
                    .when_some(vm.media.as_ref(), |p, saved| {
                        p.child(detail("disk", saved.disk.clone()))
                            .child(detail("OVMF_CODE", saved.ovmf_code.clone()))
                            .child(detail("OVMF_VARS", saved.ovmf_vars.clone()))
                    })
                    .child(button(
                        "edit-media",
                        if media_edit {
                            "cancel"
                        } else {
                            "edit disk / UEFI"
                        },
                        CYAN,
                        enabled && !locked,
                        cx,
                        |this, _, _, cx| {
                            this.toggle_media();
                            cx.notify();
                        },
                    ))
                    .when(locked, |p| {
                        p.child(
                            div()
                                .text_color(rgb(MUTED))
                                .child("UEFI защищена Secure Boot. ISO меняется отдельно."),
                        )
                    })
                    .when(media_edit && !locked, |p| {
                        let mut p = p;
                        for (id, field, path) in [
                            ("disk", MediaField::Disk, media.disk.clone()),
                            ("code", MediaField::OvmfCode, media.ovmf_code.clone()),
                            ("vars", MediaField::OvmfVars, media.ovmf_vars.clone()),
                        ] {
                            p = p
                                .child(detail(
                                    field.label(),
                                    if path.is_empty() { "none".into() } else { path },
                                ))
                                .child(button(
                                    id,
                                    "choose file...",
                                    TEXT,
                                    enabled,
                                    cx,
                                    move |this, _, _, cx| this.pick_media(field, cx),
                                ));
                        }
                        p.when(vm.media.is_none(), |p| {
                            p.child(detail("ISO", media.installer_iso.clone()))
                                .child(button(
                                    "initial-iso",
                                    "choose ISO...",
                                    TEXT,
                                    enabled,
                                    cx,
                                    |this, _, _, cx| this.pick_media(MediaField::Iso, cx),
                                ))
                        })
                        .child(detail(
                            "new QCOW2",
                            format!("{} GiB", self.storage_size_gib),
                        ))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(button(
                                    "disk-less",
                                    "− 16 GiB",
                                    TEXT,
                                    enabled && self.storage_size_gib > 64,
                                    cx,
                                    |this, _, _, cx| {
                                        this.storage_size_gib -= 16;
                                        cx.notify();
                                    },
                                ))
                                .child(button(
                                    "disk-more",
                                    "+ 16 GiB",
                                    TEXT,
                                    enabled && self.storage_size_gib < 512,
                                    cx,
                                    |this, _, _, cx| {
                                        this.storage_size_gib += 16;
                                        cx.notify();
                                    },
                                )),
                        )
                        .child(button(
                            "provision",
                            "create QCOW2 + NVRAM",
                            CYAN,
                            enabled && media.disk.is_empty() && !media.ovmf_vars.is_empty(),
                            cx,
                            |this, _, _, cx| this.provision_storage(cx),
                        ))
                        .child(button(
                            "save-media",
                            "save disk / UEFI",
                            GREEN,
                            enabled && media.complete(),
                            cx,
                            |this, _, _, cx| this.save_media(cx),
                        ))
                    }),
            )
            .child(
                section("Security")
                    .child(detail(
                        "TPM",
                        if vm.tpm2_enabled {
                            "enabled"
                        } else {
                            "disabled"
                        },
                    ))
                    .child(button(
                        "tpm",
                        if vm.tpm2_enabled {
                            "disable TPM"
                        } else {
                            "enable TPM"
                        },
                        AMBER,
                        enabled,
                        cx,
                        |this, _, _, cx| this.toggle_tpm2(cx),
                    ))
                    .child(detail(
                        "Secure Boot",
                        if locked { "enabled" } else { "disabled" },
                    ))
                    .child(button(
                        "secure-boot",
                        if locked {
                            "disable Secure Boot"
                        } else if self.pending_secure_boot.as_ref() == Some(&vm.id) {
                            "confirm new NVRAM"
                        } else {
                            "prepare Secure Boot"
                        },
                        AMBER,
                        enabled,
                        cx,
                        |this, _, _, cx| this.toggle_secure_boot(cx),
                    ))
                    .when_some(self.security_result.clone(), |p, result| p.child(result)),
            )
            .when(vm.media.is_some(), |p| p.child(self.optical_menu(vm, cx)))
            .child(
                section("Hardware identity")
                    .when_some(vm.hardware_identity.as_ref(), |p, id| {
                        p.child(detail("UUID", id.uuid.clone()))
                            .child(detail("SMBIOS", id.serial.clone()))
                            .child(detail("MAC", id.mac.clone()))
                    })
                    .when(vm.hardware_identity.is_none(), |p| {
                        p.child(button(
                            "enroll",
                            if self.pending_hardware_enroll.as_ref() == Some(&vm.id) {
                                "confirm identity change"
                            } else {
                                "create persistent identity"
                            },
                            AMBER,
                            enabled,
                            cx,
                            |this, _, _, cx| this.enroll_hardware(cx),
                        ))
                    }),
            )
            .child(section("Configuration").child(button(
                "delete",
                if self.pending_delete.as_ref() == Some(&vm.id) {
                    "confirm delete configuration"
                } else {
                    "delete configuration"
                },
                RED,
                enabled,
                cx,
                |this, _, _, cx| {
                    this.request_delete(cx);
                    cx.notify();
                },
            )))
    }

    /// Диагностика, preflight и резервные способы открыть экран.
    pub(super) fn diagnostics(
        &self,
        vm: &ipc::Machine,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let enabled = !self.action_busy && !self.refreshing;
        let can_view =
            enabled && crate::vm_state::allows("vm-viewer", &vm.state) && self.embedded.is_none();
        section("Diagnostics")
            .child(detail("guest agent", vm.guest_status.clone()))
            .child(detail("session agent", vm.session_status.clone()))
            .when_some(vm.status_error.clone(), |p, error| {
                p.child(detail("QMP error", error))
            })
            .child(button(
                "preflight",
                "check Windows readiness",
                CYAN,
                enabled,
                cx,
                |this, _, _, cx| this.check_windows_ready(cx),
            ))
            .when_some(self.preflight_report.clone(), |p, report| {
                p.children(
                    report
                        .into_iter()
                        .map(|line| div().text_size(px(12.)).child(line)),
                )
            })
            .child(button(
                "native-window",
                "open separate GPUI viewer",
                TEXT,
                can_view,
                cx,
                |this, _, _, cx| this.open_native_viewer(cx),
            ))
            .child(button(
                "spice-window",
                "open SPICE viewer",
                TEXT,
                can_view,
                cx,
                |this, _, _, cx| this.open_viewer(cx),
            ))
    }
}
