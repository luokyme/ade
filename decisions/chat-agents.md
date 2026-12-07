# 对话智能体

编号前缀：AGENTS。涵盖范围：对话（`agent_chat`）提供哪些智能体，以及被隐藏智能体在界面和设置中的处理。

### AGENTS-001 隐藏 OpenCode 和 Antigravity

- 状态：有效
- 决策：界面不提供新建 OpenCode 或 Antigravity 对话的入口，包括面板的新建按钮和空状态、命令面板（不注册对应的新建对话动作）、“继续已保存的对话”、设置页的显示开关与默认权限项、提交消息智能体的选择和自动回退、隐藏智能体对话里的 `/new`（改为打开第一个显示中的智能体）。两者的 harness 实现保留，已经打开或保存的对话仍可继续。设置文件里旧的 `opencode`、`antigravity` 值仍可读取但不生效，提交消息智能体设为这两者时按“自动”处理。从上游同步这两个智能体的改动时保持隐藏。
- 理由：用户不再需要这两个智能体出现在界面中；只隐藏不删除，已有对话不受影响，与上游同步时冲突也更小。
- 否决：删除两者的 harness 代码与设置字段（已有对话无法打开，上游同步冲突大）。
- 依据：用户 2026-12-07 要求“隐藏 opencode 和 antigravity”。
- 关联：`crates/agent_chat/src/agent_chat.rs`（`AgentKind::HIDDEN`）、`crates/agent_chat/src/agent_chat_settings.rs`、`crates/settings_content/src/settings_content.rs`（`AgentChatAgent`）、`crates/settings_ui/src/page_data.rs`。

### AGENTS-002 新增 MiniMax Code 智能体

- 状态：有效
- 决策：对话提供 MiniMax Code 智能体，与 Claude Code、Codex 并列显示。Ade 通过 `mcode acp`（ACP over stdio）驱动它，权限模式提供“询问 / 自动 / 完全访问”，默认“完全访问”；设置中有独立的显示开关和默认权限项，也可作为提交消息智能体。
- 理由：用户要求新增 MiniMax Code；它自带 ACP 服务，可复用 Antigravity 使用的通用 ACP harness。
- 依据：用户 2026-12-07 要求“新增 minimax code”。
- 关联：`crates/agent_harness/src/minimax.rs`、`crates/agent_harness/src/acp.rs`、`assets/settings/default.json`、AGENTS-001。

### AGENTS-003 智能体图标使用原厂配色

- 状态：有效
- 决策：对话界面里的智能体图标（面板标题栏和对话面板的新建按钮、空状态、对话列表、模型选择器、输入框）按各家原厂配色着色：Claude Code 为 `#D97757`，MiniMax Code 用官方标志形状，取其渐变（`#E21680` 到 `#FF633A`）的中间色 `#F03C5D`；原厂标志本身为黑白的（Codex 的 OpenAI 标志）跟随主题文字色。不统一画成灰色或黑白。
- 理由：用户要求新建图标使用原厂配色；图标按单色蒙版绘制，无法显示渐变，故取渐变中间色。
- 否决：所有新建图标统一为灰色或黑白。
- 依据：用户 2026-12-07 要求“把 harness 的新建图标，改成原厂配色，而不是统一黑白”。
- 关联：`crates/agent_chat/src/agent_panel.rs`（`agent_tint`、`HeaderButton::tint`）、`assets/icons/agent_minimax.svg`。
