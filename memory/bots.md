# Bot 体系

架构选择见 [decisions/bots.md](../decisions/bots.md)（BOT-001、BOT-003、BOT-004），手机与云端见 [decisions/mobile-sync.md](../decisions/mobile-sync.md)（MOBILE-005～007）。

## 分期（助手提出，用户 2026-12-13 认可先做电脑端）

1. 电脑端 bot：身份与记忆注入、记忆保护、bot 面板；之后是事项（items）、日志（journal）、提醒、总管写周报。
2. 云端：在 `ade_relay` 基础上保存提醒和 bot 最后的工作状态，FCM 推送。
3. React Native + Expo App（Android），热更新服务自建；2、3 期一起做。

飞书：用户 2026-12-13 表示“后续再说，预留必要的实现便利”。助手的预留思路（未确认）：事项留来源和外部 ID 字段，周报先输出 Markdown。

## 当前状态（2026-12-13，未提交）

- 已实现：`crates/agent_chat/src/bots.rs`（发现 `~/botws/*/bot.json`，生成 AGENTS.md/CLAUDE.md，新建总管和项目 bot，项目以 `project` 符号链接接入；每次运行开始注入 SOUL.md 和 MEMORY.md 前 200 行，链接的真实路径作为额外目录，总管额外加 `~/botws`；轮次结束时恢复被删的记忆行，`forget.txt` 里列出的行才真正删除）、`bot_panel.rs`（独立面板，列出 bot 及其对话、新建对话）。harness 侧 `RunRequest.instructions/extra_dirs`：Claude 用 `--append-system-prompt`/`--add-dir`，Codex 用 `developerInstructions` 和 sandbox `writableRoots`，ACP 在新对话首条消息前附加。
- 已验证：单元测试、clippy、`./script/install-linux` 安装成功；尚未在运行中的 Ade 里实测面板和真实对话。
- 未做：事项、日志、提醒、周报、bot 改名或设置智能体的界面（目前手改 `bot.json` 的 `agent` 字段）。
- 已知问题：bot 对话在当前窗口打开，输入框 @ 文件补全用的是当前窗口的项目，不是 bot 目录。
