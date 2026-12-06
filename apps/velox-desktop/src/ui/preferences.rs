//! Глобальная страница настроек Viewer и синхронизации языка.

use super::{Page, theme::*};
use crate::{
    Desktop,
    preferences::{self, VideoMode},
};
use gpui::{Context, Div, div, prelude::*, px, rgb};

impl Desktop {
    /// Открывает глобальные настройки, не изменяя оборудование ВМ.
    pub(super) fn open_preferences(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Preferences {
            self.preferences_draft = self.preferences.clone();
            self.page(Page::Preferences);
        }
        self.scan_keyboards(cx);
    }

    /// Загружает список устройств Hyprland, не блокируя UI.
    fn scan_keyboards(&mut self, cx: &mut Context<Self>) {
        if self.keyboard_loading {
            return;
        }
        self.keyboard_loading = true;
        self.keyboard_status = "Поиск клавиатур…".into();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async { preferences::keyboards() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.keyboard_loading = false;
                match result {
                    Ok(devices) => {
                        this.keyboard_devices = devices;
                        this.keyboard_status =
                            "Выбери физическую клавиатуру для Language Sync".into();
                    }
                    Err(error) => this.keyboard_status = error,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Сначала сохраняет файл; только при успехе применяет снимок настроек.
    fn save_preferences(&mut self, cx: &mut Context<Self>) {
        if self.action_busy {
            return;
        }
        let draft = self.preferences_draft.clone();
        self.action_busy = true;
        self.active_operation = Some("Сохранение настроек Desktop".into());
        cx.spawn(async move |this, cx| {
            let saved = draft.clone();
            let result = cx.background_spawn(async move { saved.save() }).await;
            let _ = this.update(cx, |this, cx| {
                this.action_busy = false;
                this.active_operation = None;
                match result {
                    Ok(()) => {
                        this.preferences = draft;
                        this.message =
                            "Настройки сохранены. Применятся при следующем открытии Viewer.".into();
                    }
                    Err(error) => this.message = format!("Ошибка сохранения: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Отдельные настройки приложения, доступные без выбранной машины.
    pub(super) fn preferences_panel(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.preferences_draft.video;
        let keyboard = self.preferences_draft.keyboard.clone();
        let busy = self.action_busy;
        let mut devices = self.keyboard_devices.clone();
        if let Some(name) = &keyboard
            && !devices.contains(name)
        {
            devices.push(name.clone());
        }
        let mut modes = div().flex().flex_wrap().gap_2();
        for (index, mode) in VideoMode::ALL.into_iter().enumerate() {
            modes = modes.child(button(
                ("video-mode", index),
                mode.name(),
                if selected == mode { CYAN } else { TEXT },
                !busy && mode.supported(),
                cx,
                move |this, _, _, cx| {
                    this.preferences_draft.video = mode;
                    cx.notify();
                },
            ));
        }
        let mut keys = div().flex().flex_col().items_start().gap_1().child(button(
            "keyboard-off",
            "off",
            if keyboard.is_none() { CYAN } else { TEXT },
            !busy,
            cx,
            |this, _, _, cx| {
                this.preferences_draft.keyboard = None;
                cx.notify();
            },
        ));
        for (index, name) in devices.into_iter().enumerate() {
            let color = if keyboard.as_ref() == Some(&name) {
                CYAN
            } else {
                TEXT
            };
            keys = keys.child(button(
                ("layout-keyboard", index),
                name.clone(),
                color,
                !busy,
                cx,
                move |this, _, _, cx| {
                    this.preferences_draft.keyboard = Some(name.clone());
                    cx.notify();
                },
            ));
        }
        div().flex().flex_col().gap_3()
            .child(div().text_size(px(15.)).child("Desktop preferences"))
            .child(section("Video renderer")
                .child(modes)
                .child(detail("selected", selected.name()))
                .child(detail("effective", selected.effective().name()))
                .child(div().text_color(rgb(MUTED)).child(
                    "full — совместимость; tiles — dirty tiles; canvas — единая область; mutable — GPU atlas; surface — отдельная GPU-текстура."
                ))
                .when(!cfg!(velox_mutable_atlas), |panel| panel.child(
                    div().text_color(rgb(AMBER)).child("mutable / surface требуют сборки с патчем GPUI.")
                )))
            .child(section("Language Sync")
                .child(detail("keyboard", keyboard.unwrap_or_else(|| "off".into())))
                .child(keys)
                .child(div().text_color(rgb(MUTED)).child(self.keyboard_status.clone()))
                .child(button("scan-keyboards", "refresh devices", CYAN,
                    !busy && !self.keyboard_loading, cx, |this, _, _, cx| this.scan_keyboards(cx))))
            .child(button("save-preferences", "save", GREEN,
                !busy, cx,
                |this, _, _, cx| this.save_preferences(cx)))
            .child(div().text_color(rgb(MUTED)).child(
                "Настройки глобальные. Применяются при следующем открытии Viewer; перезапуск Windows не требуется."
            ))
    }
}
