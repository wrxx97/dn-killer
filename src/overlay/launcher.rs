use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use gpui::{Context, PathPromptOptions, SharedString, Window};
use sysinfo::Pid;

use crate::game;
use crate::process::{self, Instance, LaunchStatus, LaunchedClient};
use crate::regions::{self, Region};

use super::Overlay;

enum LaunchOutcome {
    AlreadyRunning(Pid),
    OpenedLauncherForUpdate { local: Option<u32>, remote: u32 },
    Started(LaunchedClient),
}

impl Overlay {
    pub(super) fn watched_process_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut push_unique = |candidate: &str| {
            let candidate = candidate.trim();
            if !candidate.is_empty()
                && !names
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(candidate))
            {
                names.push(candidate.to_owned());
            }
        };
        push_unique(&self.config.settings.process_name);
        for name in game::CLIENT_EXECUTABLES {
            push_unique(name);
        }
        names
    }

    pub(super) fn first_running_client(&self) -> Option<Instance> {
        self.running_processes
            .iter()
            .find(|(name, _)| game::is_client_executable(name))
            .map(|(_, instance)| *instance)
    }

    pub(super) fn update_running_processes(
        &mut self,
        running: Vec<(String, Instance)>,
        cx: &mut Context<Self>,
    ) {
        if self.running_processes != running {
            self.running_processes = running;
            cx.notify();
        }
    }

    pub(super) fn observe_launched_clients(&mut self, cx: &mut Context<Self>) {
        let mut exited_notice = None;
        self.launched_clients.retain_mut(|client| {
            let pid = client.pid();
            match client.poll(self.running_processes.iter().map(|(_, instance)| *instance)) {
                LaunchStatus::Running => true,
                LaunchStatus::Exited(code) => {
                    exited_notice = Some(match code {
                        Some(code) => format!("客户端 PID {pid} 已退出 · 退出码 0x{code:08X}"),
                        None => format!("客户端 PID {pid} 已退出 · 退出码不可用"),
                    });
                    false
                }
            }
        });
        if let Some(message) = exited_notice {
            self.status(message, false, cx);
        }
    }

    pub(super) fn load_regions(&mut self, window: &Window, cx: &mut Context<Self>) {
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
                        let saved: Option<SharedString> =
                            view.config.settings.game_region.clone().map(Into::into);
                        view.region.update(cx, |select, cx| {
                            let from_config = select.selected_value().is_none();
                            select.set_items(options, window, cx);
                            if from_config && let Some(saved) = &saved {
                                select.set_selected_value(saved, window, cx);
                            }
                        });
                        view.regions = regions;
                        cx.notify();
                    }
                    Err(error) => view.error(error, cx),
                }
            });
        })
        .detach();
    }

    pub(super) fn launch_game(&mut self, cx: &mut Context<Self>) {
        if self.launching_game {
            return;
        }
        if let Some(instance) = self.first_running_client() {
            self.status(
                format!("游戏已在运行中（PID {}），仅支持打开一个进程", instance.pid),
                false,
                cx,
            );
            return;
        }
        let Some(selected) = self.region.read(cx).selected_value() else {
            self.status("请先选择大区", true, cx);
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

        let executable = self
            .config
            .settings
            .game_executable
            .clone()
            .or_else(|| self.discovered_executable.clone())
            .or_else(game::discover);
        if let Some(path) = executable {
            self.start_launch(path, region, cx);
        } else {
            self.pick_client_and_launch(region, cx);
        }
    }

    fn pick_client_and_launch(&mut self, region: Region, cx: &mut Context<Self>) {
        self.launching_game = true;
        self.status("未自动找到客户端，请选择 DragonNest_x64.exe", false, cx);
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
                view.launching_game = false;
                let result = selection.and_then(|paths| {
                    paths
                        .and_then(|mut paths| paths.pop())
                        .map(|path| game::validate_client(&path))
                        .transpose()
                });
                match result {
                    Ok(Some(path)) => {
                        if let Err(error) = view.change_settings(
                            |settings| {
                                settings.game_executable = Some(path.clone());
                                Ok(())
                            },
                            cx,
                        ) {
                            view.error(error, cx);
                            return;
                        }
                        view.start_launch(path, region, cx);
                    }
                    Err(error) => view.error(error, cx),
                    Ok(None) => cx.notify(),
                }
            });
        })
        .detach();
    }

    fn start_launch(&mut self, path: PathBuf, region: Region, cx: &mut Context<Self>) {
        if let Err(error) = self.change_settings(
            |settings| {
                settings.game_region = Some(region.name.clone());
                Ok(())
            },
            cx,
        ) {
            self.error(error, cx);
            return;
        }

        self.launching_game = true;
        self.status(format!("正在检查 {} 更新并启动…", region.name), false, cx);
        let names = self.watched_process_names();
        let executor = cx.background_executor().clone();
        let launch_task = executor.spawn(async move {
            for client_name in game::CLIENT_EXECUTABLES {
                if let Some(instance) = process::instances(client_name).into_iter().next() {
                    return Ok(LaunchOutcome::AlreadyRunning(instance.pid));
                }
            }
            if let Some((local, remote)) = game::check_update(&path, &region)? {
                game::launch_official(&path)?;
                return Ok(LaunchOutcome::OpenedLauncherForUpdate { local, remote });
            }
            let child = game::launch(&path, &region)?;
            LaunchedClient::new(child).map(LaunchOutcome::Started)
        });
        cx.spawn(async move |this, cx| {
            let result = launch_task.await;
            let running = executor
                .spawn(async move { scan_running_processes(&names) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.launching_game = false;
                view.update_running_processes(running, cx);
                match result {
                    Ok(LaunchOutcome::AlreadyRunning(pid)) => {
                        view.status(
                            format!("游戏已在运行中（PID {pid}），仅支持打开一个进程"),
                            false,
                            cx,
                        );
                    }
                    Ok(LaunchOutcome::OpenedLauncherForUpdate { local, remote }) => {
                        let message = match local {
                            Some(local) => format!(
                                "检测到游戏更新（本地 v{local} → 最新 v{remote}），已打开官方启动器"
                            ),
                            None => format!("检测到游戏更新（最新 v{remote}），已打开官方启动器"),
                        };
                        view.status(message, false, cx);
                    }
                    Ok(LaunchOutcome::Started(client)) => {
                        let pid = client.pid();
                        view.launched_clients.push(client);
                        view.status(format!("已启动游戏（PID {pid}）"), false, cx);
                    }
                    Err(error) => view.error(error, cx),
                }
                view.observe_launched_clients(cx);
            });
        })
        .detach();
    }

    pub(super) fn exit_process(&mut self, now: Instant, cx: &mut Context<Self>) {
        if self.process_pending
            || self
                .last_exit
                .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(2))
        {
            return;
        }
        let name = self.config.settings.process_name.clone();
        let display_name = name.clone();
        let pending_message = format!("正在退出 {name}…");
        self.run_termination(
            now,
            display_name,
            pending_message,
            move || process::terminate(&name),
            cx,
        );
    }

    pub(super) fn terminate_running_instance(
        &mut self,
        name: String,
        instance: Instance,
        cx: &mut Context<Self>,
    ) {
        if self.process_pending {
            return;
        }
        let display_name = name.clone();
        let pending_message = format!("正在退出 {name}（PID {}）…", instance.pid);
        self.run_termination(
            Instant::now(),
            display_name,
            pending_message,
            move || process::terminate_instance(&name, instance),
            cx,
        );
    }

    fn run_termination(
        &mut self,
        now: Instant,
        display_name: String,
        pending_message: String,
        terminate: impl FnOnce() -> Result<Pid> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.last_exit = Some(now);
        self.process_pending = true;
        let names = self.watched_process_names();
        self.status(pending_message, false, cx);
        let executor = cx.background_executor().clone();
        let result = executor.spawn(async move { terminate() });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let running = executor
                .spawn(async move { scan_running_processes(&names) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.process_pending = false;
                view.update_running_processes(running, cx);
                match result {
                    Ok(pid) => {
                        view.launched_clients.retain(|client| client.pid() != pid);
                        view.status(format!("已退出 {display_name}（PID {pid}）"), false, cx);
                    }
                    Err(error) => view.error(error, cx),
                }
            });
        })
        .detach();
    }
}

pub(super) fn scan_running_processes(names: &[String]) -> Vec<(String, Instance)> {
    let mut running: Vec<_> = names
        .iter()
        .flat_map(|name| {
            process::instances(name)
                .into_iter()
                .map(move |instance| (name.clone(), instance))
        })
        .collect();
    running
        .sort_unstable_by_key(|(_, instance)| (instance.created.unwrap_or(u64::MAX), instance.pid));
    running
}
