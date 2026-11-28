use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result};
use gpui::{
    App, Context, Entity, IntoElement, PathPromptOptions, Render, SharedString, Subscription, Task,
    WeakEntity, Window, WindowHandle, div, prelude::*, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::select::{Select, SelectState};
use gpui_component::{Disableable as _, Root, Sizable as _};
use sysinfo::Pid;

use crate::appearance::WindowStyle;
use crate::config::Settings;
use crate::game;
use crate::overlay::Overlay;
use crate::popup;
use crate::process::{self, Instance, LaunchStatus, LaunchedClient};
use crate::regions::{self, Region};

pub struct ProcessWindow {
    overlay: WeakEntity<Overlay>,
    executable: Option<PathBuf>,
    region: Entity<SelectState<Vec<SharedString>>>,
    regions: Vec<Region>,
    saved_region: Option<SharedString>,
    loading_regions: bool,
    instances: Option<Vec<(&'static str, Instance)>>,
    launched: Vec<LaunchedClient>,
    last_exit: Option<SharedString>,
    busy: bool,
    status: Option<(SharedString, bool)>,
    _refresh: Task<()>,
    _region_selection: Subscription,
}

enum ProcessAction {
    OpenedLauncher,
    Started(LaunchedClient),
    Ended(Pid),
}

impl ProcessWindow {
    pub fn open(
        owner: &Window,
        overlay: WeakEntity<Overlay>,
        settings: &Settings,
        cx: &mut App,
    ) -> Result<WindowHandle<Root>> {
        popup::open(
            owner,
            "龙之谷进程管理",
            size(px(490.), px(403.)),
            popup::Layout::Resizable {
                minimum: size(px(380.), px(320.)),
            },
            cx,
            |error, window, cx: &mut Context<Self>| {
                let executor = cx.background_executor().clone();
                let refresh = cx.spawn(async move |this, cx| {
                    loop {
                        let instances = executor.spawn(async { running_clients() }).await;
                        if this
                            .update(cx, |view, cx| {
                                view.update_instances(instances, cx);
                                view.observe_children(cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                        executor.timer(Duration::from_secs(2)).await;
                    }
                });
                let region = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
                let region_selection = cx.observe(&region, |_, _, cx| cx.notify());
                let view = cx.weak_entity();
                window.defer(cx, move |window, cx| {
                    let _ = view.update(cx, |view, cx| view.load_regions(window, cx));
                });
                Self {
                    overlay,
                    executable: settings.game_executable.clone().or_else(game::discover),
                    region,
                    regions: Vec::new(),
                    saved_region: settings.game_region.clone().map(Into::into),
                    loading_regions: false,
                    instances: None,
                    launched: Vec::new(),
                    last_exit: None,
                    busy: false,
                    status: error.map(|error| (error, true)),
                    _refresh: refresh,
                    _region_selection: region_selection,
                }
            },
        )
    }

    fn load_regions(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.loading_regions {
            return;
        }
        self.loading_regions = true;
        cx.notify();
        let fetch = cx.background_executor().spawn(async { regions::fetch() });
        cx.spawn_in(window, async move |this, cx| {
            let result = fetch.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.loading_regions = false;
                match result {
                    Ok(regions) => {
                        let options = regions
                            .iter()
                            .map(|region| SharedString::from(region.name.clone()))
                            .collect();
                        view.region.update(cx, |select, cx| {
                            let from_config = select.selected_value().is_none();
                            select.set_items(options, window, cx);
                            if from_config && let Some(saved) = &view.saved_region {
                                select.set_selected_value(saved, window, cx);
                            }
                        });
                        view.regions = regions;
                        view.report(Ok(format!("已加载 {} 个区服", view.regions.len())), cx);
                    }
                    Err(error) => view.report(Err(error), cx),
                }
            });
        })
        .detach();
    }

    fn update_instances(
        &mut self,
        instances: Vec<(&'static str, Instance)>,
        cx: &mut Context<Self>,
    ) {
        if self.instances.as_ref() != Some(&instances) {
            self.instances = Some(instances);
            cx.notify();
        }
    }

    fn observe_children(&mut self, cx: &mut Context<Self>) {
        let instances = self.instances.as_deref().unwrap_or_default();
        let mut last_exit = None;
        self.launched.retain_mut(|client| {
            let pid = client.pid();
            match client.poll(instances.iter().map(|(_, instance)| *instance)) {
                LaunchStatus::Running => true,
                LaunchStatus::Exited(code) => {
                    last_exit = Some(match code {
                        Some(code) => format!("客户端 PID {pid} 已退出 · 退出码 0x{code:08X}"),
                        None => format!("客户端 PID {pid} 已退出 · 退出码不可用"),
                    });
                    false
                }
            }
        });
        if let Some(message) = last_exit {
            self.last_exit = Some(message.into());
            cx.notify();
        }
    }

    fn report(&mut self, result: Result<String>, cx: &mut Context<Self>) {
        self.status = Some(match result {
            Ok(message) => (message.into(), false),
            Err(error) => (format!("{error:#}").into(), true),
        });
        cx.notify();
    }

    fn pick_client(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 DragonNest_x64.exe".into()),
        });
        cx.spawn(async move |this, cx| {
            let selection = selection
                .await
                .context("文件选择器已关闭")
                .and_then(|result| result);
            let _ = this.update(cx, move |view, cx| {
                view.busy = false;
                let result = selection.and_then(|paths| {
                    paths
                        .and_then(|mut paths| paths.pop())
                        .map(|path| game::validate_client(&path))
                        .transpose()
                });
                match result {
                    Ok(Some(path)) => {
                        let saved = view
                            .overlay
                            .update(cx, |overlay, cx| {
                                overlay.change_settings(
                                    |settings| {
                                        settings.game_executable = Some(path.clone());
                                        Ok(())
                                    },
                                    cx,
                                )
                            })
                            .and_then(std::convert::identity);
                        match saved {
                            Ok(()) => {
                                view.executable = Some(path);
                                view.report(Ok("已选择客户端".into()), cx);
                            }
                            Err(error) => view.report(Err(error), cx),
                        }
                    }
                    Err(error) => view.report(Err(error), cx),
                    Ok(None) => cx.notify(),
                }
            });
        })
        .detach();
    }

    fn launch(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.executable.clone() else {
            return;
        };
        let Some(selected) = self.region.read(cx).selected_value() else {
            return;
        };
        let Some(region) = self
            .regions
            .iter()
            .find(|region| region.name == selected.as_ref())
            .cloned()
        else {
            return;
        };
        let saved = self
            .overlay
            .update(cx, |overlay, cx| {
                overlay.change_settings(
                    |settings| {
                        settings.game_region = Some(region.name.clone());
                        Ok(())
                    },
                    cx,
                )
            })
            .and_then(std::convert::identity);
        if let Err(error) = saved {
            self.report(Err(error), cx);
            return;
        }

        self.saved_region = Some(region.name.clone().into());
        let result = cx.background_executor().spawn(async move {
            let child = game::launch(&path, &region)?;
            LaunchedClient::new(child).map(ProcessAction::Started)
        });
        self.perform("正在启动客户端…", result, cx);
    }

    fn launch_official(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.executable.clone() else {
            return;
        };
        let result = cx.background_executor().spawn(async move {
            game::launch_official(&path)?;
            Ok(ProcessAction::OpenedLauncher)
        });
        self.perform("正在打开官方启动器…", result, cx);
    }

    fn terminate(&mut self, name: &'static str, instance: Instance, cx: &mut Context<Self>) {
        let result = cx.background_executor().spawn(async move {
            process::terminate_instance(name, instance).map(ProcessAction::Ended)
        });
        self.perform("正在结束进程…", result, cx);
    }

    fn perform(
        &mut self,
        message: &'static str,
        result: Task<Result<ProcessAction>>,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.report(Ok(message.into()), cx);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let instances = executor.spawn(async { running_clients() }).await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                view.update_instances(instances, cx);
                let result = result.map(|action| match action {
                    ProcessAction::OpenedLauncher => {
                        "已打开官方启动器，请在启动器内选择区服".into()
                    }
                    ProcessAction::Started(client) => {
                        let pid = client.pid();
                        view.launched.push(client);
                        format!("已发起客户端启动（PID {pid}）")
                    }
                    ProcessAction::Ended(pid) => {
                        view.launched.retain(|client| client.pid() != pid);
                        format!("已结束客户端（PID {pid}）")
                    }
                });
                view.observe_children(cx);
                view.report(result, cx);
            });
        })
        .detach();
    }
}

fn running_clients() -> Vec<(&'static str, Instance)> {
    let mut clients: Vec<_> = [game::EXECUTABLE, game::REBORN_EXECUTABLE]
        .into_iter()
        .flat_map(|name| {
            process::instances(name)
                .into_iter()
                .map(move |instance| (name, instance))
        })
        .collect();
    clients
        .sort_unstable_by_key(|(_, instance)| (instance.created.unwrap_or(u64::MAX), instance.pid));
    clients
}

impl Render for ProcessWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = WindowStyle::current(cx);
        let path = self.executable.as_ref().map_or_else(
            || "未找到客户端，请选择 DragonNest_x64.exe".into(),
            |path| path.display().to_string(),
        );
        let instances = self.instances.as_deref().unwrap_or_default();
        let cannot_launch = self.busy || self.executable.is_none();
        let selected_region = self.region.read(cx).selected_value().is_some();
        let heading = match &self.instances {
            None => "正在读取进程…".into(),
            Some(instances) => format!("运行中的客户端（{}）", instances.len()),
        };
        div()
            .id("process-manager")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().text_size(px(13.)).child(path))
                            .child(
                                Button::new("choose-client")
                                    .label("选择客户端")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|view, _, _, cx| view.pick_client(cx))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Select::new(&self.region)
                                        .placeholder(if self.loading_regions {
                                            "正在读取区服…"
                                        } else {
                                            "选择区服"
                                        })
                                        .accessibility_label("选择区服")
                                        .disabled(self.loading_regions || self.regions.is_empty()),
                                ),
                            )
                            .child(
                                Button::new("reload-regions")
                                    .label("刷新区服")
                                    .disabled(self.loading_regions)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.load_regions(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                Button::new("official-launcher")
                                    .label("官方启动器")
                                    .disabled(cannot_launch)
                                    .on_click(
                                        cx.listener(|view, _, _, cx| view.launch_official(cx)),
                                    ),
                            )
                            .child(
                                Button::new("launch-client")
                                    .primary()
                                    .label("启动游戏")
                                    .disabled(
                                        cannot_launch || self.loading_regions || !selected_region,
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| view.launch(cx))),
                            ),
                    )
                    .children(self.status.as_ref().map(|(message, failed)| {
                        div()
                            .when(*failed, |line| line.font_weight(gpui::FontWeight::SEMIBOLD))
                            .child(message.clone())
                    }))
                    .children(
                        self.last_exit
                            .as_ref()
                            .map(|message| div().child(message.clone())),
                    )
                    .child(heading)
                    .when(
                        self.instances.as_ref().is_some_and(Vec::is_empty),
                        |layout| layout.child(div().child("暂无运行中的客户端")),
                    )
                    .children(instances.iter().copied().map(|(name, instance)| {
                        let label = if instance.created.is_some() {
                            format!("{name} · PID {}", instance.pid)
                        } else {
                            format!("{name} · PID {} · 无法读取进程身份", instance.pid)
                        };
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(style.surface(0x1118249e))
                            .child(label)
                            .child(
                                Button::new(("end-client", instance.pid.as_u32() as u64))
                                    .danger()
                                    .with_size(px(24.))
                                    .label("结束")
                                    .disabled(self.busy || instance.created.is_none())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.terminate(name, instance, cx)
                                    })),
                            )
                    })),
            )
    }
}
