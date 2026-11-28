use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    Context, Div, IntoElement, Pixels, Render, Window, WindowControlArea, div, prelude::*, px,
    relative, rgb, size, transparent_black,
};
use gpui_component::Disableable as _;
use gpui_component::select::Select;

use crate::appearance::WindowStyle;
use crate::config::TaskDefinition;
use crate::countdown::{Countdown, ceil_seconds};
use crate::icons::{ButtonIcon, button as icon_button};

use super::Overlay;

const OVERLAY_PADDING: Pixels = px(12.);
const OVERLAY_GAP: Pixels = px(8.);

impl Overlay {
    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let pinned = self.config.settings.topmost;
        let pin_label = if pinned { "取消置顶" } else { "置顶" };
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("drag-area")
                    .flex_1()
                    .py_1()
                    .text_size(px(15.))
                    .child("DN Killer")
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(
                icon_button("settings", ButtonIcon::Settings, "设置").on_click(cx.listener(
                    |view, _, window, cx| {
                        if let Err(error) = view.open_settings(window, cx) {
                            view.error(error, cx);
                        }
                    },
                )),
            )
            .child(
                icon_button("topmost", ButtonIcon::Pin(pinned), pin_label).on_click(cx.listener(
                    |view, _, window, cx| {
                        if let Err(error) = view.toggle_topmost(window, cx) {
                            view.error(error, cx);
                        }
                    },
                )),
            )
            .child(
                icon_button("minimize", ButtonIcon::Minimize, "最小化")
                    .on_click(|_, window, _| window.minimize_window()),
            )
            .child(
                icon_button("close", ButtonIcon::Close, "退出应用")
                    .on_click(|_, window, _| window.remove_window()),
            )
    }

    fn render_launch_bar(&self, cx: &mut Context<Self>) -> Div {
        let selected_region = self.region.read(cx).selected_value().is_some();
        let client_running = self.first_running_client().is_some();
        let launch_label = if client_running {
            "游戏已在运行中"
        } else {
            "启动游戏"
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .mb_1()
            .child(
                div().flex_1().min_w_0().child(
                    Select::new(&self.region)
                        .placeholder(if self.loading_regions {
                            "正在读取区服…"
                        } else {
                            "选择大区"
                        })
                        .accessibility_label("选择大区")
                        .disabled(self.loading_regions || self.regions.is_empty()),
                ),
            )
            .when(!self.loading_regions && self.regions.is_empty(), |row| {
                row.child(
                    icon_button("reload-regions", ButtonIcon::Restart, "刷新区服")
                        .on_click(cx.listener(|view, _, window, cx| view.load_regions(window, cx))),
                )
            })
            .child(
                icon_button("launch-game", ButtonIcon::LaunchGame, launch_label)
                    .disabled(
                        self.launching_game
                            || self.loading_regions
                            || !selected_region
                            || client_running,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.launch_game(cx))),
            )
            .child(
                icon_button("new-task", ButtonIcon::Add, "新增任务").on_click(cx.listener(
                    |view, _, window, cx| {
                        if let Err(error) = view.open_task_editor(None, window, cx) {
                            view.error(error, cx);
                        }
                    },
                )),
            )
    }

    fn render_process_section(&self, style: WindowStyle, cx: &mut Context<Self>) -> Div {
        let settings = &self.config.settings;
        let target = if settings.process_name.is_empty() {
            "未配置退出进程"
        } else {
            &settings.process_name
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(self.running_processes.is_empty(), |container| {
                container.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .mb_1()
                        .text_size(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{target} · 未运行")),
                        )
                        .children(settings.exit_hotkey.map(|key| {
                            div()
                                .flex_shrink_0()
                                .rounded_sm()
                                .px_1()
                                .text_size(px(11.))
                                .bg(style.surface(0x33415b9e))
                                .child(format!("{key} 退出"))
                        })),
                )
            })
            .children(self.running_processes.iter().map(|(name, instance)| {
                let click_name = name.clone();
                let instance = *instance;
                let hover_bg = style.surface(0xa62c3bff);
                let active_bg = style.surface(0xc23546ff);
                div()
                    .id(("running-process", instance.pid.as_u32() as u64))
                    .w_full()
                    .min_h(px(44.))
                    .px_3()
                    .py_2()
                    .mb_1()
                    .rounded_md()
                    .border_1()
                    .border_color(transparent_black())
                    .bg(style.surface(0x182638b8))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).border_color(rgb(0xff7a85)))
                    .active(move |s| s.bg(active_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.terminate_running_instance(click_name.clone(), instance, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .rounded_sm()
                                    .px_2()
                                    .py(px(2.))
                                    .font_family("Consolas")
                                    .text_size(px(12.))
                                    .bg(style.surface(0x33415bb8))
                                    .child(format!("PID {}", instance.pid)),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(settings.exit_hotkey.map(|key| {
                                div()
                                    .rounded_sm()
                                    .px_1()
                                    .text_size(px(11.))
                                    .bg(style.surface(0x33415b9e))
                                    .child(key.to_string())
                            }))
                            .child(div().text_size(px(12.)).child("点击即可退出进程")),
                    )
            }))
    }

    fn render_task_row(
        &self,
        task: &TaskDefinition,
        now: Instant,
        style: WindowStyle,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = task.id;
        let active = self.countdowns.get(&id);
        let left = active
            .map(|countdown| ceil_seconds(countdown.remaining(now)))
            .unwrap_or(task.duration);
        let progress = active.map_or(0., |countdown| countdown.progress(now));
        let color = if progress > 0.5 {
            0x85b5ff
        } else if progress > 0.2 {
            0xffc468
        } else {
            0xff8a83
        };
        let (play_icon, play_label) = if active.is_some() {
            (ButtonIcon::Restart, "重启")
        } else {
            (ButtonIcon::Start, "开始")
        };
        div()
            .h(px(36.))
            .flex()
            .flex_col()
            .rounded_md()
            .overflow_hidden()
            .bg(style.surface(0x1118249e))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(task.title.clone()),
                    )
                    .children(task.hotkey.map(|key| {
                        div()
                            .rounded_sm()
                            .px_1()
                            .text_size(px(11.))
                            .bg(style.surface(0x33415b9e))
                            .child(key.to_string())
                    }))
                    .child(
                        div()
                            .w(px(62.))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .font_family("Consolas")
                            .text_size(px(13.))
                            .child(clock_text(left)),
                    )
                    .child(
                        icon_button(("start", id), play_icon, play_label).on_click(cx.listener(
                            move |view, _, _, cx| {
                                if let Some(task) =
                                    view.config.tasks.iter().find(|task| task.id == id)
                                {
                                    view.countdowns.insert(
                                        id,
                                        Countdown::new(
                                            Instant::now(),
                                            Duration::from_secs(task.duration),
                                        ),
                                    );
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        icon_button(("edit", id), ButtonIcon::Edit, "编辑").on_click(cx.listener(
                            move |view, _, window, cx| {
                                if let Err(error) = view.open_task_editor(Some(id), window, cx) {
                                    view.error(error, cx);
                                }
                            },
                        )),
                    )
                    .child(
                        icon_button(("delete", id), ButtonIcon::Delete, "删除任务").on_click(
                            cx.listener(move |view, _, _, cx| {
                                if let Err(error) = view.delete_task(id, cx) {
                                    view.error(error, cx);
                                }
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(2.))
                    .bg(rgb(0x33415b))
                    .child(div().h_full().w(relative(progress)).bg(rgb(color))),
            )
    }

    fn render_content(&self, style: WindowStyle, cx: &mut Context<Self>) -> Div {
        let now = Instant::now();
        let mut tasks: Vec<_> = self.config.tasks.iter().collect();
        tasks.sort_by_key(|task| {
            self.countdowns
                .get(&task.id)
                .map_or((true, Duration::ZERO), |countdown| {
                    (false, countdown.remaining(now))
                })
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.render_launch_bar(cx))
            .child(self.render_process_section(style, cx))
            .when(tasks.is_empty(), |container| {
                container.child(div().py_2().child("暂无倒计时任务"))
            })
            .children(
                tasks
                    .into_iter()
                    .map(|task| self.render_task_row(task, now, style, cx)),
            )
    }

    fn render_footer(&self) -> Option<Div> {
        let key_status = self.last_key.map(|event| {
            let action = if event.pressed { "按下" } else { "松开" };
            let source = if event.background { "后台" } else { "前台" };
            format!("{} {action} · {source}", event.shortcut)
        });
        let speech_error = self
            .speech_error
            .as_ref()
            .filter(|_| self.config.settings.voice_enabled);
        (self.notice.is_some() || speech_error.is_some() || key_status.is_some()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_shrink_0()
                .text_size(px(12.))
                .children(self.notice.as_ref().map(|notice| {
                    div()
                        .when(notice.is_error, |line| {
                            line.font_weight(gpui::FontWeight::SEMIBOLD)
                        })
                        .child(notice.text.clone())
                }))
                .children(speech_error.map(|error| {
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(error.clone())
                }))
                .children(key_status)
        })
    }
}

impl Render for Overlay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = WindowStyle::current(cx);
        let toolbar = self.render_toolbar(cx);
        let page = self.render_content(style, cx);
        let footer = self.render_footer();
        let list_height = Rc::new(Cell::new(px(0.)));
        let child_height = list_height.clone();
        let last_fit = self.last_list_fit.clone();
        div()
            .on_children_prepainted(move |children, window, cx| {
                if window.is_maximized() {
                    last_fit.set(None);
                    return;
                }
                let [toolbar, _, footer @ ..] = children.as_slice() else {
                    return;
                };
                let limit = window.display(cx).map_or(px(520.), |display| {
                    display.visible_bounds().size.height * 0.75
                });
                let height = fit_height(
                    toolbar.size.height,
                    list_height.get(),
                    footer.first().map(|bounds| bounds.size.height),
                    limit,
                );
                if last_fit.replace(Some(height)) != Some(height)
                    && window.viewport_size().height != height
                {
                    window.defer(cx, move |window, _| {
                        window.resize(size(window.viewport_size().width, height));
                    });
                }
            })
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(OVERLAY_GAP)
            .p(OVERLAY_PADDING)
            .bg(style.background())
            .text_color(style.foreground())
            .text_size(px(13.))
            .child(toolbar)
            .child(
                div()
                    .on_children_prepainted(move |children, _, _| {
                        if let Some(content) = children.first() {
                            child_height.set(content.size.height);
                        }
                    })
                    .id("task-list")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .child(page.flex_shrink_0()),
            )
            .children(footer)
    }
}

fn fit_height(toolbar: Pixels, list: Pixels, footer: Option<Pixels>, limit: Pixels) -> Pixels {
    let mut height = OVERLAY_PADDING * 2. + OVERLAY_GAP + toolbar + list + px(2.);
    if let Some(footer) = footer {
        height += OVERLAY_GAP + footer;
    }
    height.min(limit).max(px(130.)).ceil()
}

fn clock_text(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds / 60) % 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_fit_includes_full_content_and_wrapped_status_before_limiting_height() {
        assert_eq!(
            fit_height(px(28.), px(104.), Some(px(36.)), px(600.)),
            px(210.)
        );
        assert_eq!(
            fit_height(px(28.), px(104.), Some(px(36.)), px(200.)),
            px(200.)
        );
    }

    #[test]
    fn formats_countdown_clock_text() {
        assert_eq!(clock_text(15), "00:15");
        assert_eq!(clock_text(65), "01:05");
        assert_eq!(clock_text(3661), "1:01:01");
    }
}
