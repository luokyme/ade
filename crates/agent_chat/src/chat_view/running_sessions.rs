use super::*;
use crate::{
    agent_panel::{agent_logo, agent_tint, glyph, open_chat},
    chat_style::{accent, popover_card, text_faint, tracked_upper, ui, working_animation},
    session::{AgentStore, ChatOutcome, SessionSummary},
};
use gpui::{
    AnimationExt as _, App, ClickEvent, Context, CursorStyle, DismissEvent, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable, FontWeight, Hsla, IntoElement, ParentElement, Render,
    RenderOnce, SharedString, Styled, Subscription, TaskExt as _, Transformation, Window, div,
    percentage, point, px, svg,
};
use i18n::t;
use std::{path::Path, time::Duration};
use ui::{Clickable, IconName, Toggleable, Tooltip, prelude::*};
use workspace::{MultiWorkspace, OpenMode, Workspace};

const POPOVER_WIDTH: f32 = 352.;
const POPOVER_MAX_HEIGHT: f32 = 420.;
const TOP_OFFSET: f32 = 8.;
const BUTTON_HEIGHT: f32 = 30.;
const SPINNER_PERIOD: Duration = Duration::from_secs(2);

/// Room kept above the first transcript row so it starts below the floating button.
pub(super) const TOP_CLEARANCE: f32 = BUTTON_HEIGHT + 2.;

struct RunningChats {
    running: Vec<SessionSummary>,
    unread: Vec<SessionSummary>,
}

impl RunningChats {
    fn collect(store: &AgentStore, cx: &App) -> Self {
        Self::from_sessions(store.summaries(|_| true, cx))
    }

    fn from_sessions(sessions: Vec<SessionSummary>) -> Self {
        let mut running = Vec::new();
        let mut unread = Vec::new();
        for session in sessions {
            if session.working || session.needs_input {
                running.push(session);
            } else if session.unseen {
                unread.push(session);
            }
        }
        running
            .sort_by_key(|session| (!session.needs_input, std::cmp::Reverse(session.updated_at)));
        unread.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        Self { running, unread }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChatStatus {
    Working,
    Input,
    Done,
    Failed,
}

impl ChatStatus {
    fn of(session: &SessionSummary) -> Self {
        if session.needs_input {
            Self::Input
        } else if session.working {
            Self::Working
        } else if session.outcome == Some(ChatOutcome::Errored) {
            Self::Failed
        } else {
            Self::Done
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Working => t!("Working"),
            Self::Input => t!("Input"),
            Self::Done => t!("Done"),
            Self::Failed => t!("Failed"),
        }
    }

    fn color(self, cx: &App) -> Hsla {
        let status = cx.theme().status();
        match self {
            Self::Working | Self::Input => accent(cx),
            Self::Done => status.success,
            Self::Failed => status.error,
        }
    }
}

#[derive(IntoElement)]
struct RunningSessionsTrigger {
    id: ElementId,
    spinner_id: SharedString,
    running: usize,
    unread: usize,
    selected: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl RunningSessionsTrigger {
    fn new(
        id: impl Into<ElementId>,
        spinner_id: SharedString,
        running: usize,
        unread: usize,
    ) -> Self {
        Self {
            id: id.into(),
            spinner_id,
            running,
            unread,
            selected: false,
            on_click: None,
        }
    }
}

impl Clickable for RunningSessionsTrigger {
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn cursor_style(self, _: CursorStyle) -> Self {
        self
    }
}

impl Toggleable for RunningSessionsTrigger {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl RenderOnce for RunningSessionsTrigger {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let hover = colors.element_hover;
        let text_muted = colors.text_muted;
        let text = colors.text;
        let success = cx.theme().status().success;
        let selected = self.selected;
        let RunningSessionsTrigger {
            id,
            spinner_id,
            running,
            unread,
            on_click,
            ..
        } = self;
        h_flex()
            .id(id)
            .h(px(BUTTON_HEIGHT))
            .px(px(11.))
            .gap(px(7.))
            .rounded_full()
            .border_1()
            .border_color(colors.border)
            .bg(colors.elevated_surface_background)
            .shadow_md()
            .cursor_pointer()
            .text_size(ui(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(text)
            .when(selected, |this| this.bg(hover))
            .hover(move |style| style.bg(hover))
            .tooltip(Tooltip::text(t!("Show running chats")))
            .child(if running > 0 {
                svg()
                    .path(IconName::LoadCircle.path())
                    .flex_none()
                    .size(px(13.))
                    .text_color(text_muted)
                    .with_animation(
                        spinner_id,
                        working_animation(SPINNER_PERIOD),
                        |icon, delta| {
                            icon.with_transformation(Transformation::rotate(percentage(delta)))
                        },
                    )
                    .into_any_element()
            } else {
                glyph(IconName::AgentChatRoundLine, 13., text_muted).into_any_element()
            })
            .child(t!("{count} chats running", count = running))
            .when(unread > 0, |this| {
                this.child(
                    h_flex()
                        .gap(px(4.))
                        .pl(px(2.))
                        .child(div().size(px(5.)).rounded_full().bg(success))
                        .child(
                            div()
                                .text_size(ui(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_muted)
                                .child(t!("{count} unread", count = unread)),
                        ),
                )
            })
            .when_some(on_click, |this, on_click| {
                this.on_click(move |event, window, cx| on_click(event, window, cx))
            })
    }
}

struct RunningSessionsPopover {
    store: Entity<AgentStore>,
    focus_handle: FocusHandle,
    _store: Subscription,
}

impl RunningSessionsPopover {
    fn new(store: Entity<AgentStore>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&store, |_, _, cx| cx.notify());
        Self {
            store,
            focus_handle: cx.focus_handle(),
            _store: subscription,
        }
    }

    fn render_row(&self, session: SessionSummary, cx: &mut Context<Self>) -> AnyElement {
        let status = ChatStatus::of(&session);
        let colors = cx.theme().colors();
        let hover = colors.element_hover;
        let store = self.store.clone();
        let id: SharedString = session.id.clone().into();
        let spinner_id = SharedString::from(format!("agent-running-chat-spinner-{}", session.id));
        let row_id = SharedString::from(format!("agent-running-chat-{}", session.id));
        let project = project_name(&session.project_root);
        h_flex()
            .id(row_id)
            .w_full()
            .gap(px(8.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(7.))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |_, _, window, cx| {
                cx.emit(DismissEvent);
                jump_to_session(store.clone(), id.clone(), window, cx);
            }))
            .child(status_icon(status, spinner_id, cx))
            .child(glyph(
                agent_logo(session.kind),
                13.,
                agent_tint(session.kind).unwrap_or(colors.text_muted),
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(ui(13.))
                            .text_color(colors.text)
                            .child(session.title.clone()),
                    )
                    .child(
                        h_flex()
                            .gap(px(4.))
                            .min_w_0()
                            .text_size(ui(11.))
                            .text_color(colors.text_muted)
                            .child(glyph(IconName::AgentFolder, 11., text_faint(cx)))
                            .child(div().min_w_0().truncate().child(project))
                            .when_some(session.branch, |this, branch| {
                                this.child(div().flex_none().child("·")).child(
                                    div().min_w_0().truncate().child(SharedString::from(branch)),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(ui(11.))
                    .text_color(status.color(cx))
                    .child(status.label()),
            )
            .into_any_element()
    }

    fn render_section(
        &self,
        label: SharedString,
        sessions: Vec<SessionSummary>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .child(
                div()
                    .px(px(8.))
                    .pt(px(6.))
                    .pb(px(3.))
                    .text_size(ui(10.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().colors().text_muted)
                    .child(tracked_upper(label.as_ref())),
            )
            .children(
                sessions
                    .into_iter()
                    .map(|session| self.render_row(session, cx)),
            )
    }
}

impl EventEmitter<DismissEvent> for RunningSessionsPopover {}

impl Focusable for RunningSessionsPopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RunningSessionsPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chats = RunningChats::collect(self.store.read(cx), cx);
        let text_muted = cx.theme().colors().text_muted;
        let mut body = v_flex()
            .id("agent-running-chats-list")
            .w_full()
            .max_h(px(POPOVER_MAX_HEIGHT))
            .overflow_y_scroll();
        if chats.running.is_empty() && chats.unread.is_empty() {
            body = body.child(
                div()
                    .px(px(10.))
                    .py(px(12.))
                    .text_size(ui(12.))
                    .text_color(text_muted)
                    .child(t!("No chats running")),
            );
        } else {
            if !chats.running.is_empty() {
                body = body.child(self.render_section(t!("Running chats"), chats.running, cx));
            }
            if !chats.unread.is_empty() {
                body = body.child(self.render_section(t!("Finished, unread"), chats.unread, cx));
            }
        }
        popover_card(cx)
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .w(px(POPOVER_WIDTH))
            .child(body)
    }
}

fn project_name(path: &Path) -> SharedString {
    path.file_name()
        .map(|name| SharedString::from(name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| SharedString::from(path.display().to_string()))
}

fn status_icon(status: ChatStatus, spinner_id: SharedString, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    match status {
        ChatStatus::Working => svg()
            .path(IconName::LoadCircle.path())
            .flex_none()
            .size(px(14.))
            .text_color(colors.text_muted)
            .with_animation(
                spinner_id,
                working_animation(SPINNER_PERIOD),
                |icon, delta| icon.with_transformation(Transformation::rotate(percentage(delta))),
            )
            .into_any_element(),
        ChatStatus::Input => {
            glyph(IconName::AgentChatRoundLine, 14., accent(cx)).into_any_element()
        }
        ChatStatus::Done => {
            glyph(IconName::AgentCheck, 14., cx.theme().status().success).into_any_element()
        }
        ChatStatus::Failed => glyph(
            IconName::AgentDangerTriangle,
            14.,
            cx.theme().status().error,
        )
        .into_any_element(),
    }
}

fn has_root(workspace: &Entity<Workspace>, root: &Path, cx: &App) -> bool {
    workspace
        .read(cx)
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .any(|worktree| worktree.read(cx).abs_path().as_ref() == root)
}

fn jump_to_session(store: Entity<AgentStore>, id: SharedString, window: &mut Window, cx: &mut App) {
    let opening = store.update(cx, |store, cx| store.open_session(&id, cx));
    let origin = window.window_handle().downcast::<MultiWorkspace>();
    window
        .spawn(cx, async move |cx| -> anyhow::Result<()> {
            let session = opening.await?;
            let project_root = session.read_with(cx, |session, _| {
                session.metadata().project_root().to_path_buf()
            });
            let target = cx.update(|_, cx| {
                cx.windows()
                    .into_iter()
                    .filter_map(|window| window.downcast::<MultiWorkspace>())
                    .find_map(|handle| {
                        let multi = handle.read(cx).ok()?;
                        let workspace = multi
                            .workspaces()
                            .find(|workspace| has_root(workspace, &project_root, cx))?
                            .clone();
                        Some((handle, workspace))
                    })
            })?;
            if let Some((handle, workspace)) = target {
                handle.update(cx, |multi, window, cx| {
                    window.activate_window();
                    if multi.workspaces().any(|held| *held == workspace) {
                        multi.activate(workspace, None, window, cx);
                    }
                    multi.workspace().update(cx, |workspace, cx| {
                        open_chat(workspace, session, window, cx)
                    });
                })?;
                return Ok(());
            }
            let Some(origin) = origin else {
                anyhow::bail!("no project window is open");
            };
            if crate::bots::bot_home(&project_root).is_some() {
                origin.update(cx, |multi, window, cx| {
                    window.activate_window();
                    multi.workspace().update(cx, |workspace, cx| {
                        open_chat(workspace, session.clone(), window, cx)
                    });
                })?;
                return Ok(());
            }
            let opened = origin.update(cx, |multi, window, cx| {
                window.activate_window();
                multi.open_project(vec![project_root], OpenMode::Activate, window, cx)
            })?;
            let workspace = opened.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                open_chat(workspace, session, window, cx)
            })?;
            Ok(())
        })
        .detach_and_log_err(cx);
}

impl ChatView {
    pub(super) fn render_running_sessions(&self, cx: &Context<Self>) -> AnyElement {
        if self.subagent.is_some() {
            return gpui::Empty.into_any_element();
        }
        let chats = RunningChats::collect(self.store.read(cx), cx);
        let store = self.store.clone();
        let entity_id = cx.entity_id();
        let trigger = RunningSessionsTrigger::new(
            SharedString::from(format!("agent-running-sessions-{entity_id}")),
            SharedString::from(format!("agent-running-sessions-spinner-{entity_id}")),
            chats.running.len(),
            chats.unread.len(),
        );
        h_flex()
            .absolute()
            .top(px(TOP_OFFSET))
            .left_0()
            .right_0()
            .justify_center()
            .child(
                PopoverMenu::new(SharedString::from(format!(
                    "agent-running-sessions-popover-{entity_id}"
                )))
                .trigger(trigger)
                .menu(move |_, cx| {
                    let store = store.clone();
                    Some(cx.new(|cx| RunningSessionsPopover::new(store, cx)))
                })
                .anchor(Anchor::TopCenter)
                .attach(Anchor::BottomCenter)
                .offset(point(px(0.), px(6.))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AgentKind,
        session::tests::{feed_events, new_store},
    };
    use gpui::TestAppContext;
    use project::FakeFs;

    fn ids(sessions: &[SessionSummary]) -> Vec<String> {
        sessions.iter().map(|session| session.id.clone()).collect()
    }

    fn id_of(session: &Entity<AgentSession>, cx: &TestAppContext) -> String {
        session.read_with(cx, |session, _| session.metadata().id.clone())
    }

    #[gpui::test]
    async fn running_and_unread_chats_span_every_project(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let working = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, "/project-a".into(), cx)
        });
        let finished = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Codex, "/project-b".into(), cx)
        });
        let read = store.update(cx, |store, cx| {
            store.create_session(AgentKind::MinimaxCode, "/project-c".into(), cx)
        });
        feed_events(&working, Vec::new(), cx);
        let finished_id = id_of(&finished, cx);
        store.update(cx, |store, cx| {
            store.update_session_metadata(
                &finished_id,
                |metadata| {
                    metadata.unseen = true;
                    metadata.outcome = Some(ChatOutcome::Completed);
                },
                cx,
            );
        });
        let read_id = id_of(&read, cx);
        store.update(cx, |store, cx| {
            store.update_session_metadata(
                &read_id,
                |metadata| {
                    metadata.unseen = true;
                    metadata.outcome = Some(ChatOutcome::Completed);
                },
                cx,
            );
        });
        read.update(cx, |session, cx| session.mark_seen(cx));

        let chats = store.read_with(cx, |store, cx| RunningChats::collect(store, cx));
        assert_eq!(ids(&chats.running), [id_of(&working, cx)]);
        assert_eq!(ids(&chats.unread), [finished_id]);

        finished.update(cx, |session, cx| session.mark_seen(cx));
        let chats = store.read_with(cx, |store, cx| RunningChats::collect(store, cx));
        assert_eq!(ids(&chats.running), [id_of(&working, cx)]);
        assert!(chats.unread.is_empty());
    }

    #[gpui::test]
    async fn jumping_to_a_session_opens_its_chat(cx: &mut TestAppContext) {
        cx.update(|cx| {
            workspace::AppState::test(cx);
            editor::init(cx);
        });
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        store.update(cx, |store, _| store.skip_plan_usage());
        let project =
            project::Project::test(FakeFs::new(cx.executor()), [directory.path()], cx).await;
        let session = store.update(cx, |store, cx| {
            store.create_session(AgentKind::Claude, directory.path().to_path_buf(), cx)
        });
        let id: SharedString = id_of(&session, cx).into();
        let (multi, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        cx.update(|window, cx| jump_to_session(store.clone(), id, window, cx));
        cx.run_until_parked();
        let opened = multi.read_with(cx, |multi, cx| {
            multi.workspaces().any(|workspace| {
                workspace
                    .read(cx)
                    .items_of_type::<ChatView>(cx)
                    .any(|view| view.read(cx).session() == &session)
            })
        });
        assert!(opened);
    }
}
