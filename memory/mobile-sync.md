# 手机端对话同步

架构选择见 [decisions/mobile-sync.md](../decisions/mobile-sync.md)（MOBILE 系列；手机端已改为原生 App，云端改为保存提醒和 bot 最后状态，见 MOBILE-005～007，下文部署现状仍是 PWA 和不存储的中继）。

## 功能范围（用户 2026-12-01 确认“做1-13”）

1. 会话列表（标题、项目、运行中 / 等待输入 / 未读）
2. 查看会话内容（用户消息、Markdown 回复、可折叠的思考、工具调用摘要和输出）
3. 实时流式显示
4. 发送消息，运行中发送的消息进入排队
5. 停止运行
6. 回答权限请求和提问
7. 在已有项目里新建对话
8. 切换模型、推理级别、权限模式
9. 图片附件
10. 只读 diff
11. 完成或需要输入时推送通知
12. 子代理详情、后台任务、额度、斜杠命令补全、技能选择
13. 编辑或分叉历史消息、置顶、归档、重命名、删除会话

2026-12-01 追加（MOBILE-004）：一台 Ade 一个配对地址、跨项目；手机首页分“项目 / 对话”两个标签页，项目页可新建对话，可以浏览整个文件系统，并在电脑上打开项目；顶栏要尽量紧凑（用户要求“布局上要高效”）。

不做：语音输入。以下是助手采用的默认处理，用户未明确表态：桌面和手机同时发消息时按到达顺序排队、不加锁；中继域名用 `ade.ioto.top`，可在设置中修改。

## 中继服务器环境（2026-12-01 核实）

- `ssh root@ioto.top`：Debian 12 x86_64，1 核，内存约 1 GB（空闲约 250 MB），中继必须是轻量的静态二进制。
- 443 端口由 haproxy 接收，只有 SNI `www.cloudflare.com` 转给 xray，其余转给 Caddy（`127.0.0.1:8443`）；Caddy 还监听 80 端口；`/etc/caddy/Caddyfile` 通过 import 加载 `/opt/caddy/sites.d/*.caddy`，每个站点单独一个文件。新站点只需新增一个文件，不用改 haproxy。
- haproxy 的 `timeout server 1m` 会断开空闲超过 1 分钟的 WebSocket，两端需要心跳。
- `*.ioto.top` 已能解析到这台服务器（`ade.ioto.top` 可以直接用）。服务器上还跑着 RustDesk（211xx 端口）、xray、Next.js 等服务，修改前先备份配置并征得用户确认。

## 部署与验证现状（2026-12-01）

- 中继 `crates/ade_relay`（二进制 `ade-relay`，PWA 页面在 `web/` 下，编译时嵌入二进制）已部署到 ioto.top：`/usr/local/bin/ade-relay`，systemd 服务 `ade-relay`（DynamicUser，监听 `127.0.0.1:18780`，`MemoryMax=64M`），Caddy 站点 `/opt/caddy/sites.d/ade.ioto.top.caddy`。部署经用户 2026-12-01 确认。
- `/var/lib/ade-relay/vapid.key` 是 Web Push 的 VAPID 私钥。删除或更换后，手机已有的通知订阅全部失效，需要在手机上重新开启通知。
- 重新部署：`CC_x86_64_unknown_linux_musl=musl-gcc cargo build --release -p ade_relay --target x86_64-unknown-linux-musl`，先 scp 到 `/usr/local/bin/ade-relay.new`，再 `mv` 覆盖并 `systemctl restart ade-relay`。Ade 和手机都会自动重连。
- Ade 端在 `crates/agent_chat/src/mobile_sync.rs`，配对信息和推送订阅保存在 `<data_dir>/agent_sessions/mobile_sync.json`（权限 0600）。
- 已实测：用独立数据目录启动的 Ade，加上 Node 模拟的手机，经公网中继跑通了新建、打开、流式回复、权限请求、切换权限和完成通知；PWA 用无头 Chrome 截图检查过。尚未实测：真机（iOS/Android）安装 PWA、Web Push 真机收到通知、手机上传图片。
