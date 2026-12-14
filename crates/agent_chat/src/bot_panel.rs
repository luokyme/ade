use crate::{
    AgentChatSettings, ToggleBotPanel,
    agent_panel::{
        agent_chat_enabled, agent_logo, agent_tint, format_time_ago, open_chat, store_for,
    },
    bots::{self, Bot, BotKind},
    session::{AgentStore, SessionSummary},
};
use anyhow::Result;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, PathPromptOptions, Render, SharedString, Subscription, Task, WeakEntity, Window, px,
};
use i18n::{n, t};
use settings::{DockSide, Settings as _};
use std::path::PathBuf;
use time::OffsetDateTime;
use ui::{ButtonLike, IconButton, IconName, IconSize, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Toast, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotificationId,
};

const BOT_PANEL_KEY: &str = "BotPanel";

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleBotPanel, window, cx| {
            if agent_chat_enabled(cx) {
                workspace.toggle_panel_focus::<BotPanel>(window, cx);
            }
        });
    })
    .detach();
}

pub struct BotPanel {
    workspace: WeakEntity<Workspace>,
    store: Entity<AgentStore>,
    focus_handle: FocusHandle,
    bots: Vec<Bot>,
    load_error: Option<SharedString>,
    loading: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl BotPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _, cx| {
            let store = store_for(workspace, cx);
            let workspace = cx.entity().downgrade();
            cx.new(|cx| {
                let mut panel = Self {
                    _subscriptions: vec![cx.observe(&store, |_, _, cx| cx.notify())],
                    workspace,
                    store,
                    focus_handle: cx.focus_handle(),
                    bots: Vec::new(),
                    load_error: None,
                    loading: Task::ready(()),
                };
                panel.reload(cx);
                panel
            })
        })
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.loading = cx.spawn(async move |this, cx| {
            let discovered = cx.background_spawn(async { bots::discover() }).await;
            this.update(cx, |this, cx| {
                match discovered {
                    Ok(bots) => {
                        this.bots = bots;
                        this.load_error = None;
                    }
                    Err(error) => this.load_error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
            .log_err();
        });
    }

    fn show_error(&self, error: anyhow::Error, cx: &mut App) {
        let message = t!(
            "Couldn't create the bot: {error}",
            error = format!("{error:#}")
        );
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(NotificationId::unique::<BotPanel>(), message.to_string()),
                    cx,
                );
            })
            .log_err();
    }

    fn create_bot(
        &mut self,
        create: impl FnOnce() -> Result<PathBuf> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let created = cx.background_spawn(async move { create() }).await;
            this.update(cx, |this, cx| {
                if let Err(error) = created {
                    this.show_error(error, cx);
                }
                this.reload(cx);
            })
            .log_err();
        })
        .detach();
    }

    fn create_chief(&mut self, cx: &mut Context<Self>) {
        self.create_bot(bots::create_chief, cx);
    }

    fn add_project_bot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t!("Choose Project")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(project) = picked
                .await
                .ok()
                .and_then(|result| result.log_err())
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            this.update(cx, |this, cx| {
                this.create_bot(move || bots::create_project_bot(&project), cx)
            })
            .log_err();
        })
        .detach();
    }

    fn new_chat(&mut self, bot: &Bot, window: &mut Window, cx: &mut Context<Self>) {
        let kind = bot.agent();
        let home = bot.home.clone();
        let store = self.store.clone();
        self.workspace
            .update(cx, |workspace, cx| {
                let session = store.update(cx, |store, cx| store.start_new_chat(kind, home, cx));
                open_chat(workspace, session, window, cx);
            })
            .log_err();
    }

    fn open_session(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let task = self
            .store
            .update(cx, |store, cx| store.open_session(&id, cx));
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let session = task.await?;
            workspace.update_in(cx, |workspace, window, cx| {
                open_chat(workspace, session, window, cx)
            })
        })
        .detach_and_log_err(cx);
    }

    fn render_toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .px_2()
            .h(px(32.))
            .flex_none()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Label::new(t!("Bots"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        IconButton::new("bots-refresh", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text(t!("Refresh")))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .child(
                        IconButton::new("bots-add-project", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text(t!("New Project Bot…")))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_project_bot(window, cx)),
                            ),
                    ),
            )
    }

    fn render_bot(&self, index: usize, bot: &Bot, now: i64, cx: &Context<Self>) -> AnyElement {
        let (icon, subtitle): (IconName, SharedString) = match bot.config.kind {
            BotKind::Chief => (IconName::Star, t!("All projects")),
            BotKind::Project => (
                IconName::Folder,
                bot.projects
                    .iter()
                    .map(|project| project.target.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
                    .into(),
            ),
        };
        let agent = bot.agent();
        let new_chat_bot = bot.clone();
        let mut sessions: Vec<SessionSummary> = self
            .store
            .read(cx)
            .sessions_in(std::slice::from_ref(&bot.home), cx)
            .into_iter()
            .filter(|session| !session.archived && session.parent_id.is_none())
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));

        let mut logo = Icon::new(agent_logo(agent)).size(IconSize::Small);
        logo = match agent_tint(agent) {
            Some(tint) => logo.color(Color::Custom(tint)),
            None => logo.color(Color::Default),
        };
        v_flex()
            .w_full()
            .pb_2()
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .w_full()
                    .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(bot.config.name.clone()).truncate())
                            .when(!subtitle.is_empty(), |this| {
                                this.child(
                                    Label::new(subtitle)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .truncate(),
                                )
                            }),
                    )
                    .child(
                        ButtonLike::new(("bot-new-chat", index))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(logo)
                                    .child(Icon::new(IconName::Plus).size(IconSize::XSmall)),
                            )
                            .tooltip(Tooltip::text(t!("New Chat")))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.new_chat(&new_chat_bot, window, cx)
                            })),
                    ),
            )
            .children(sessions.into_iter().map(|session| {
                let status: Option<SharedString> = if session.needs_input {
                    Some(t!("Waiting for you"))
                } else if session.working {
                    Some(t!("Working"))
                } else {
                    None
                };
                let id = session.id.clone();
                h_flex()
                    .id(SharedString::from(format!("bot-chat-{}", session.id)))
                    .pl(px(30.))
                    .pr_2()
                    .py(px(3.))
                    .gap_2()
                    .w_full()
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().colors().ghost_element_hover))
                    .child(
                        Label::new(crate::session::display_title(&session.title))
                            .size(LabelSize::Small)
                            .truncate()
                            .flex_1(),
                    )
                    .when_some(status, |this, status| {
                        this.child(
                            Label::new(status)
                                .size(LabelSize::XSmall)
                                .color(Color::Accent),
                        )
                    })
                    .child(
                        Label::new(format_time_ago(session.updated_at, now))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_session(id.clone(), window, cx)
                    }))
            }))
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for BotPanel {}

impl Focusable for BotPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BotPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let has_chief = self
            .bots
            .iter()
            .any(|bot| bot.config.kind == BotKind::Chief);
        v_flex()
            .id("bot-panel")
            .key_context("BotPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_toolbar(cx))
            .child(
                v_flex()
                    .id("bot-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pt_1()
                    .when_some(self.load_error.clone(), |this, error| {
                        this.child(
                            div().px_2().py_1().child(
                                Label::new(error).size(LabelSize::Small).color(Color::Error),
                            ),
                        )
                    })
                    .children(
                        self.bots
                            .iter()
                            .enumerate()
                            .map(|(index, bot)| self.render_bot(index, bot, now, cx)),
                    )
                    .when(!has_chief, |this| {
                        this.child(
                            div().px_2().py_1().child(
                                Button::new("bots-create-chief", t!("Create Chief Bot"))
                                    .start_icon(Icon::new(IconName::Star).size(IconSize::Small))
                                    .on_click(cx.listener(|this, _, _, cx| this.create_chief(cx))),
                            ),
                        )
                    })
                    .when(self.bots.is_empty() && self.load_error.is_none(), |this| {
                        this.child(
                            div().px_2().py_1().child(
                                Label::new(t!(
                                    "Bots live in ~/botws. Create the chief bot, or add a bot for a project with +."
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            ),
                        )
                    }),
            )
    }
}

impl Panel for BotPanel {
    fn persistent_name() -> &'static str {
        "Bot Panel"
    }

    fn panel_key() -> &'static str {
        BOT_PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        match AgentChatSettings::get_global(cx).dock {
            DockSide::Left => DockPosition::Left,
            DockSide::Right => DockPosition::Right,
        }
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let dock = match position {
            DockPosition::Left | DockPosition::Bottom => DockSide::Left,
            DockPosition::Right => DockSide::Right,
        };
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            content.agent_chat.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, _: &Window, _: &App) -> gpui::Pixels {
        px(300.)
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        agent_chat_enabled(cx).then_some(IconName::Star)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some(n!("Bots"))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleBotPanel)
    }

    fn activation_priority(&self) -> u32 {
        10
    }

    fn enabled(&self, cx: &App) -> bool {
        agent_chat_enabled(cx)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if active {
            if agent_chat_enabled(cx) {
                self.reload(cx);
            } else {
                cx.emit(PanelEvent::Close);
            }
        }
    }
}
