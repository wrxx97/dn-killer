mod launcher;
mod view;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use async_channel::Receiver;
use gpui::{
    Context, Entity, Pixels, SharedString, Subscription, Task, Window, WindowHandle, prelude::*, px,
};
use gpui_component::Root;
use gpui_component::select::SelectState;

use crate::appearance::WindowStyle;
use crate::config::{Config, ConfigStore, Settings};
use crate::countdown::Countdown;
use crate::forms::{TaskForm, shortcut_from_keystroke};
use crate::game;
use crate::hotkey::Hotkey;
use crate::keyboard::{KeyEvent, KeyboardListener};
use crate::native_window;
use crate::process::{Instance, LaunchedClient};
use crate::regions::Region;
use crate::settings_window::SettingsWindow;
use crate::speech::{self, Reminder};
use crate::task_editor::TaskEditor;
use crate::tray::{self, TrayAction};

use self::launcher::scan_running_processes;

pub struct Overlay {
    _keyboard: Option<KeyboardListener>,
    _system_shortcut: Subscription,
    _region_selection: Subscription,
    _key_events: Task<()>,
    _clock: Task<()>,
    _process_poll: Task<()>,
    _speech_events: Task<()>,
    _tray_events: Task<()>,
    _tray: Option<tray_icon::TrayIcon>,
    speech: Option<Sender<Reminder>>,
    store: Option<ConfigStore>,
    pub(super) config: Config,
    pub(super) discovered_executable: Option<PathBuf>,
    pub(super) region: Entity<SelectState<Vec<SharedString>>>,
    pub(super) regions: Vec<Region>,
    pub(super) loading_regions: bool,
    pub(super) launching_game: bool,
    pub(super) running_processes: Vec<(String, Instance)>,
    pub(super) launched_clients: Vec<LaunchedClient>,
    pub(super) countdowns: HashMap<u64, Countdown>,
    settings_window: Option<WindowHandle<Root>>,
    task_editor: Option<WindowHandle<Root>>,
    pub(super) last_list_fit: Rc<Cell<Option<Pixels>>>,
    pub(super) last_key: Option<KeyEvent>,
    pub(super) notice: Option<Notice>,
    pub(super) speech_error: Option<SharedString>,
    pub(super) process_pending: bool,
    pub(super) last_exit: Option<Instant>,
}

pub(super) struct Notice {
    pub(super) text: SharedString,
    pub(super) is_error: bool,
}

impl Overlay {
    pub fn new(
        keyboard: Result<KeyboardListener>,
        events: Receiver<KeyEvent>,
        (store, config, config_error): (Option<ConfigStore>, Config, Option<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut error = config_error;
        let keyboard = keyboard
            .map_err(|cause| {
                error.get_or_insert(format!("键盘监听启动失败 · {cause:#}"));
            })
            .ok();
        let main_window = window.window_handle().window_id();
        let overlay = cx.weak_entity();
        let system_shortcut = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == main_window
                && shortcut_from_keystroke(&event.keystroke) == Some(Hotkey::ALT_F4)
                && overlay.upgrade().is_some_and(|view| {
                    let view = view.read(cx);
                    view._keyboard.is_some() && view.uses_hotkey(Hotkey::ALT_F4)
                })
            {
                // Raw Input triggers the bound action. Consume the normal close on this window.
                cx.stop_propagation();
            }
        });

        if let Err(cause) = native_window::set_topmost(window, config.settings.topmost) {
            error.get_or_insert(cause.to_string());
        }
        if let Err(cause) = native_window::install_drag_cursor(window) {
            error.get_or_insert(cause.to_string());
        }

        let (tray_actions, actions) = async_channel::unbounded();
        let tray = tray::create(tray_actions)
            .map_err(|cause| {
                error.get_or_insert(format!("系统托盘不可用 · {cause:#}"));
            })
            .ok();
        let tray_events = cx.spawn_in(window, async move |this, cx| {
            while let Ok(action) = actions.recv().await {
                if this
                    .update_in(cx, |view, window, cx| match action {
                        TrayAction::Show => {
                            if let Err(error) = native_window::show(window) {
                                view.error(error, cx);
                            }
                        }
                        TrayAction::Quit => window.remove_window(),
                    })
                    .is_err()
                {
                    break;
                }
            }
        });

        let keyboard_ready = keyboard.is_some();
        let key_events = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this.update(cx, |view, cx| view.on_key(event, cx)).is_err() {
                    return;
                }
            }
            if keyboard_ready {
                let _ = this.update(cx, |view, cx| view.status("后台键盘监听已停止", true, cx));
            }
        });

        let executor = cx.background_executor().clone();
        let clock = cx.spawn(async move |this, cx| {
            loop {
                executor.timer(Duration::from_millis(100)).await;
                if this.update(cx, |view, cx| view.tick(cx)).is_err() {
                    break;
                }
            }
        });

        let poll_executor = cx.background_executor().clone();
        let process_poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(names) = this.update(cx, |view, _| view.watched_process_names()) else {
                    break;
                };
                let running = poll_executor
                    .spawn(async move { scan_running_processes(&names) })
                    .await;
                if this
                    .update(cx, |view, cx| {
                        view.update_running_processes(running, cx);
                        view.observe_launched_clients(cx);
                    })
                    .is_err()
                {
                    break;
                }
                poll_executor.timer(Duration::from_millis(1500)).await;
            }
        });

        let region = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let region_selection = cx.observe(&region, |_, _, cx| cx.notify());
        let view = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |view, cx| view.load_regions(window, cx));
        });

        let (speech_results, results) = async_channel::unbounded();
        let (speech, speech_error) = match speech::start(speech_results) {
            Ok(speech) => (Some(speech), None),
            Err(error) => (None, Some(format!("{error:#}").into())),
        };
        let speech_events = cx.spawn(async move |this, cx| {
            while let Ok(result) = results.recv().await {
                if this
                    .update(cx, |view, cx| {
                        view.speech_error = result.err().map(|error| format!("{error:#}").into());
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });

        let discovered_executable = game::discover();

        Self {
            _keyboard: keyboard,
            _system_shortcut: system_shortcut,
            _region_selection: region_selection,
            _key_events: key_events,
            _clock: clock,
            _process_poll: process_poll,
            _speech_events: speech_events,
            _tray_events: tray_events,
            _tray: tray,
            speech,
            store,
            config,
            discovered_executable,
            region,
            regions: Vec::new(),
            loading_regions: false,
            launching_game: false,
            running_processes: Vec::new(),
            launched_clients: Vec::new(),
            countdowns: HashMap::new(),
            settings_window: None,
            task_editor: None,
            last_list_fit: Rc::default(),
            last_key: None,
            notice: error.map(|text| Notice {
                text: text.into(),
                is_error: true,
            }),
            speech_error,
            process_pending: false,
            last_exit: None,
        }
    }

    fn on_key(&mut self, event: KeyEvent, cx: &mut Context<Self>) {
        if !event.shortcut.is_function_key() && !self.uses_hotkey(event.shortcut) {
            return;
        }
        let editor_active = [self.settings_window, self.task_editor]
            .into_iter()
            .flatten()
            .any(|handle| {
                handle
                    .update(cx, |_, window, _| window.is_window_active())
                    .unwrap_or(false)
            });
        if editor_active {
            return;
        }
        self.last_key = Some(event);
        if event.pressed {
            if self.config.settings.exit_hotkey == Some(event.shortcut) {
                self.exit_process(event.received_at, cx);
            }
        } else {
            for task in &self.config.tasks {
                if task.hotkey == Some(event.shortcut) {
                    self.countdowns.insert(
                        task.id,
                        Countdown::new(event.received_at, Duration::from_secs(task.duration)),
                    );
                }
            }
        }
        cx.notify();
    }

    fn uses_hotkey(&self, shortcut: Hotkey) -> bool {
        self.config.settings.exit_hotkey == Some(shortcut)
            || self
                .config
                .tasks
                .iter()
                .any(|task| task.hotkey == Some(shortcut))
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.countdowns.is_empty() {
            return;
        }
        let now = Instant::now();
        self.countdowns
            .retain(|_, countdown| countdown.deadline > now);
        if self.config.settings.voice_enabled
            && let Some(speech) = &self.speech
        {
            let settings = &self.config.settings;
            let lead = Duration::from_secs(settings.voice_lead);
            for task in &self.config.tasks {
                let Some(countdown) = self.countdowns.get_mut(&task.id) else {
                    continue;
                };
                let Some(seconds) = countdown.take_reminder(now, lead) else {
                    continue;
                };
                let reminder = Reminder {
                    text: reminder_text(&settings.voice_template, &task.title, seconds),
                    seconds,
                    deadline: countdown.deadline,
                };
                if speech.send(reminder).is_err() {
                    self.speech = None;
                    self.speech_error
                        .get_or_insert_with(|| "语音线程已停止".into());
                    break;
                }
            }
        }
        cx.notify();
    }

    pub(super) fn open_task_editor(
        &mut self,
        id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if let Some(handle) = self.task_editor
            && let Ok(result) = handle.update(cx, |_, window, _| native_window::show(window))
        {
            return result;
        }
        let task = id
            .map(|id| {
                self.config
                    .tasks
                    .iter()
                    .find(|task| task.id == id)
                    .context("找不到该任务")
            })
            .transpose()?;
        let overlay = cx.weak_entity();
        self.task_editor = Some(TaskEditor::open(window, overlay, task, cx)?);
        Ok(())
    }

    pub(super) fn open_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if let Some(handle) = self.settings_window
            && let Ok(result) = handle.update(cx, |_, window, _| native_window::show(window))
        {
            return result;
        }
        let overlay = cx.weak_entity();
        self.settings_window = Some(SettingsWindow::open(
            window,
            overlay,
            &self.config.settings,
            cx,
        )?);
        Ok(())
    }

    pub fn change_settings(
        &mut self,
        change: impl FnOnce(&mut Settings) -> Result<()>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut next = self.config.clone();
        change(&mut next.settings)?;
        if next.settings != self.config.settings {
            self.persist(next)?;
            WindowStyle::apply(&self.config.settings, cx);
            cx.notify();
        }
        Ok(())
    }

    pub(super) fn toggle_topmost(&mut self, window: &Window, cx: &mut Context<Self>) -> Result<()> {
        let previous = self.config.settings.topmost;
        native_window::set_topmost(window, !previous)?;
        let result = self.change_settings(
            |settings| {
                settings.topmost = !previous;
                Ok(())
            },
            cx,
        );
        if result.is_err() {
            let _ = native_window::set_topmost(window, previous);
        }
        result
    }

    pub fn save_task(&mut self, form: &TaskForm, cx: &mut Context<Self>) -> Result<()> {
        let mut next = self.config.clone();
        let id = form.id.map_or_else(|| next.next_task_id(), Ok)?;
        let task = form.definition(id, cx)?;
        let reset = if form.id.is_some() {
            let existing = next
                .tasks
                .iter_mut()
                .find(|task| task.id == id)
                .context("找不到该任务")?;
            let reset = existing.duration != task.duration;
            *existing = task;
            reset
        } else {
            next.tasks.push(task);
            false
        };
        self.persist(next)?;
        if reset {
            self.countdowns.remove(&id);
        }
        self.status("已保存", false, cx);
        Ok(())
    }

    pub fn delete_task(&mut self, id: u64, cx: &mut Context<Self>) -> Result<()> {
        let mut next = self.config.clone();
        next.tasks.retain(|task| task.id != id);
        self.persist(next)?;
        self.countdowns.remove(&id);
        self.status("任务已删除", false, cx);
        Ok(())
    }

    fn persist(&mut self, next: Config) -> Result<()> {
        self.store.as_ref().context("配置目录不可用")?.save(&next)?;
        self.config = next;
        Ok(())
    }

    pub(super) fn status(
        &mut self,
        text: impl Into<SharedString>,
        is_error: bool,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(Notice {
            text: text.into(),
            is_error,
        });
        cx.notify();
    }

    pub(super) fn error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.status(format!("{error:#}"), true, cx);
    }
}

pub fn list_height(task_count: usize) -> Pixels {
    px(155. + 40. * task_count.clamp(1, 6) as f32)
}

pub fn load_config() -> (Option<ConfigStore>, Config, Option<String>) {
    match ConfigStore::new() {
        Ok(store) => match store.load() {
            Ok(config) => (Some(store), config, None),
            Err(error) => {
                let mut config = Config::default();
                config.settings.exit_hotkey = None;
                (
                    Some(store),
                    config,
                    Some(format!("配置读取失败，已使用默认值 · {error:#}")),
                )
            }
        },
        Err(error) => (None, Config::default(), Some(format!("{error:#}"))),
    }
}

fn reminder_text(template: &str, title: &str, seconds: u64) -> String {
    let seconds = seconds.to_string();
    let mut rest = template;
    let mut text = String::new();
    while let Some(open) = rest.find('{') {
        text.push_str(&rest[..open]);
        rest = &rest[open..];
        if let Some(suffix) = rest.strip_prefix("{title}") {
            text.push_str(title);
            rest = suffix;
        } else if let Some(suffix) = rest.strip_prefix("{left}") {
            text.push_str(&seconds);
            rest = suffix;
        } else {
            text.push('{');
            rest = &rest[1..];
        }
    }
    text.push_str(rest);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_reminder_template_placeholders() {
        assert_eq!(
            reminder_text("{title}还有{left}秒", "火球", 10),
            "火球还有10秒"
        );
        assert_eq!(reminder_text("{unknown} {left}", "火球", 5), "{unknown} 5");
    }
}
