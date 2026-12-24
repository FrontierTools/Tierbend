# Tierbend

多厂商、多账号 API 聚合池。一个本地 `/v1` 入口，把配置里的供应商与账号直接合成一个池；按并发、限速、亲和、压缩与套餐额度自动调度。

- 运行态是桌面窗口（Tauri / WebView2），关闭窗口最小化到托盘；托盘右键显示统一池剩余进度、近 24h 用量与各账号剩余。
- 不依赖 CC Switch，不读取 CC Switch 的数据库或额度。
- 不修改真实 Codex/Claude 配置，除非在「Agent 接入」页面主动打开对应开关。

## 启动（Windows 桌面版）

桌面版产物已生成在 `dist/`（Rust + Tauri 2 单一可执行程序，内嵌前端资源，不需要另起 Web 服务，也不需要打开浏览器）：

- 可通过 `cargo build --release` 或 `scripts/build-desktop.ps1` 生成 `dist/Tierbend.exe` 与安装包；也可以直接运行免安装版（保持 `Tierbend.exe` 与 `WebView2Loader.dll` 同目录）。
- `dist/` 为本地构建产物目录，不随源码仓库提交。

首次运行体验：

- 不弹控制台窗口（release 为 Windows GUI 子系统）；出现 Tierbend 桌面窗口，关闭窗口收起到右下角托盘，右键托盘可看统一池/近 24h/各账号进度并退出。
- 自动在 `%APPDATA%\Tierbend\` 生成 `config.yaml`、`tierbend.db` 与 `.tierbend\secrets.json`（也可把 `config.yaml` 放在 exe 同目录或当前目录优先使用）。
- 桌面窗口通过 WebView 初始化脚本自动写入面板口令，打开即进「用量」，无需手动翻密钥文件；在「配置」可复制客户端 API Key，在「供应商」填写各厂商 Key（然后重启或保存即热生效）。
- 需要系统有 Microsoft Edge WebView2 Runtime（Windows 11 默认自带；缺失时启动会弹错误提示）。

从源码构建（开发/命令行）：

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release                       # 生成 target/release/tierbend.exe（GUI 子系统）
.\scripts\build-desktop.ps1                 # 可选：重打 NSIS 安装包到 dist\（需要 npx）
.\target\debug\tierbend.exe               # 调试构建：桌面窗口 + 托盘 + 控制台日志
.\target\debug\tierbend.exe serve         # 无窗口后台服务（CLI/调试用）
.\target\debug\tierbend.exe check         # 校验并打印配置摘要
```

说明：`npx @tauri-apps/cli@^2 build --bundles nsis` 本机用 MinGW 工具链时需设置 `CARGO_BUILD_JOBS=1` 与 `CFLAGS=-O1` 避免 sqlite C 编译 OOM（构建脚本已内置）；`dist/` 的二进制由该流程产出。release 版仍支持 `tierbend.exe check -c ...` 输出（被管道/重定向捕获时正常）。

内部本地地址（桌面窗口通过它加载内嵌控制台，也可在浏览器中手动访问，但需口令）：

| 地址 | 用途 |
|---|---|
| `http://127.0.0.1:15723/` | 控制台（桌面窗口内嵌同一页面） |
| `http://127.0.0.1:15723/v1` | 唯一 API Base URL |
| `/v1/models` | 模型清单 |
| `/v1/responses` | OpenAI Responses（支持 Responses WebSocket `ws://` 升级，Codex 新版默认优先走 WS） |
| `/v1/chat/completions` | OpenAI Chat Completions（含流式） |
| `/v1/messages` | Anthropic Messages（含流式） |

示例配置的 `client_keys` 是占位值 `sk-local-pool-please-change`，空 `dashboard_token` 同理：首次加载自动替换为随机值并持久化到 `<配置目录>/.tierbend/secrets.json`（不改 `config.yaml`）。桌面窗口自动使用该口令；从普通浏览器打开时才需要在 401 页面输入 `.tierbend/secrets.json` 里的 `dashboard_token`。`env_file: ../keys.env` 只作为本地密钥来源；`keys.env`、`.tierbend/`、`*.db` 都不要提交。

## 界面（精简版）

- **用量（已合并原「总览」「用量统计」）**：
  - 资源池面板标题为下拉标签「资源池用量 / 资源池进度」（用量视图右侧保留 5小时/日/周/月时间轴）：**资源池用量**为按时间推进的每日消耗柱状图，纵轴为百分比并自适应（默认半程刻度 = (100/30)% × 月套餐数；周度 (100/7)%/天、5 小时 20%/h 同理，超出时按最大值放大），无基准线；时间轴按最早有效样本桶靠左对齐（标准槽位数 5/24/7/30 固定，少量数据不再挤在最右端）；每个时间桶柱体按各 API 当天实际消耗百分比堆叠着色（柱总高为各 API 消耗百分比之和），**鼠标指向柱体显示该时间桶每个 API 的具体消耗百分比与合计**。**资源池进度**隐藏时间轴按钮、固定月视图，为按日的**进度**折线图：进度 = 池均已用% ÷ 池均时间进度%（100% 参考线 = 与时间进度持平，<100% 落后、>100% 超前），纵轴显示进度百分比；预测按各账号近期日均速度外推并**封顶 100%**，续费前无法用尽显示「续费前不会达到上限」；标题显示「已用 X% · 进度 Y%」，底部显示近期日均与图例、逐账号「已用/超出进度/日均/重置日期/续费时预计/是否达上限」；月度周期按自然月长度修正（12-22 → 01-22 为 31 天，不再固定 30 天导致日均与倒计时失真）。首屏先渲染图表框架与骨架，数据返回后填充，不再显示「加载中/正在读取」文字占位。
  - 「Tierbend 模式用量统计」：位于资源池使用额度下方，为按时间横轴的堆叠柱状图（X 轴时间桶，5 小时 / 日按小时、周 / 月按天，固定槽位与资源池用量图一致、最早有数据桶靠左排布；上段官方橙 `#f59e0b`、下段聚合蓝紫渐变，柱顶不显示数值、悬停 Tooltip 分列官方/聚合/合计；空数据显示网格框架与「当前时间范围内暂无请求样本」）。按 5 小时 / 日 / 周 / 月切换；仅由下方应用筛选标签 `[data-filter-app]` 过滤（默认全部，不再在图内单设 Agent 下拉），选中某应用后图表只统计该应用的时间柱并同步聚合占比。下方保留 ChatGPT / Claude Code 官方订阅套餐额度卡片。
  - 「资源池使用额度」：左侧固定大额度仪表（小仪表放大）展示聚合口径数字（启用 API 百分比算术平均：月度/周度/5小时已用与剩余；外层下半弧 = 月度剩余、中层 150° 上半弧 = 5 小时剩余、中层 150° 下半弧 = 周度剩余，余量均从左往右绘制；内层菱形仅作装饰；任一窗口无额度参数时该段用浅靛色虚线标识，和额度耗尽底轨区分）；右侧从上到下排列单个 API 额度卡片，固定 4 个可见位置，更多时列表内滚动。单个 API 的月/周/5小时三种图形均使用该 API 同一账号颜色。
  - 每个账号的余量用紧凑仪表显示：最外层下半弧 = 月度剩余，中层 150° 上半弧 = 5 小时剩余、150° 下半弧 = 周度剩余（两侧各留 30° 间隙），内层菱形仅作装饰不再显示额度；月/周/5 小时余量均从左往右绘制，无 5 小时/周/月限额的窗口改用浅靛色虚线。悬停 / 键盘聚焦显示详细 Tooltip（每月 / 每周 / 5 小时剩余百分比、已用金额、**具体重置日期时间 + 倒计时**、时间进度与消耗快慢判断、更新时间），点击卡片重新查询额度。OpenCode Go 通过上游 `GET /zen/go/v1/usage` 实时读取 **5 小时 / 本周 / 本月** 已用百分比与重置时间；其它配置了 `quota` 的账号回退周期预算；免费通道单列。停用的账号/供应商不展示（供应商页折叠管理）。
  - 下方「用量」：范围（当天 / 近 7 天 / 近 30 天 / 全部）、应用芯片（带 Logo）、供应商、模型、状态筛选；四格 KPI（总成本、总请求数、真实消耗 Tokens、缓存命中率）；成本 / Tokens / 请求切换的分色堆叠趋势图（点色条或图例只看该账号，点空白复位）；数据面板含 **请求日志 / 供应商 / 模型 / 应用** 四个页签，除明细外提供成本、Tokens、缓存命中率、成功率、速度 tok/s、首字（TTFT）聚合。
- **供应商**：添加 / 编辑 / 删除供应商与账号（添加为两步面板：先按名称/网址搜索并选择预设，再只需填写 API Key 并勾选/填写模型；预设自动预填协议、地址、鉴权、请求头与模型路由，多账号 / 并发 / 用量接口 / 请求适配等收进默认折叠的「高级设置」）。供应商卡片与预设选择面板使用内嵌的真实品牌图标（来源 CC Switch MIT 仓库，覆盖 18 家预设，无运行时依赖；未识别供应商回退首字母）。模型可勾选预设模型或每行写一个模型名（支持 `别名 = 上游模型, priority=2`；删掉某行即移除该供应商在该路由下的目标）。保存前完整校验，先备份为 `config.yaml.bak`，再原子替换并热重载。默认只显示启用供应商与账号，已停用的折叠在底部；删除供应商会自动清理相关路由目标（若会删空全部路由则拒绝）；供应商页卡片不展示套餐容量进度、剩余百分比与校准入口，仅保留协议/鉴权/网络徽标、账号状态与启停/清冷却；添加页标签统一为「套餐额度、套餐 / 余额、套餐 / 按量计费、按量计费」（按量计费沿用原余额绿色）并剔除 OAuth-only 预设（GitHub Copilot）。
- **聚合**：默认聚合「全部供应商」自动包含全部已配置供应商、账号与模型；可新建自定义聚合，从已配置供应商勾选成员，并在一家供应商下单独勾选进入该聚合的账号（未单独限制的供应商跟随全部账号）。自定义聚合走独立入口 `/agg/<id>/v1`（只调度所选供应商/账号的模型）。聚合卡片展示「默认聚合模型」并支持点击笔头图标就地改名（默认将 `deepseek-v4.1-flash` 这类 `-v版本` 后缀省略为 `deepseek`，也可手动自定义）；该名称联动 Agent 注入、模型列表与 Codex 模型目录，请求时由服务端解析回真实路由别名，不再把模型版本拼进注入的模型名。
- **Agent**：共 18 张卡片：Claude Code、Claude Desktop、Codex、Antigravity，以及按 CC Switch 接入逻辑新增的 Grok Build、OpenCode、OpenClaw、Hermes、Pi、MiniMax Code、Kimi Code、DeepSeek Harness、Oh My Pi、GitHub Copilot CLI、WorkBuddy、CodeBuddy CLI、ZCode、Qoder CLI（Gemini CLI 需原生 Gemini `/v1beta` 入站转换，暂未纳入）。新适配统一把 `tierbend` 供应商/模型表写入各客户端配置并指向本机 `/v1`（成功后仍需在对应客户端里选择 `tierbend/<模型>`），支持 JSON5/JSONC、YAML、TOML、DSH profile YAML、多版本路径（OpenCode jsonc/json、Oh My Pi yaml/yml、WorkBuddy/Qoder 国内/国际版）并沿用启用前快照/停用恢复。每张卡片只显示接入开关、协议标签与聚合/模型摘要 chips（不再显示长说明文字），「配置」弹窗可单独选择聚合、池内模型，并新增「配置文件路径」字段：默认填入展开后的主配置文件绝对路径（支持 `~` 与 `{home}/{localappdata}/{appdata}` 模板），可手动改为非典型安装的实际路径，保存后启用/重新写入按覆盖路径读写（其余附随文件仍按默认路径），留空或填默认路径即恢复默认。Claude Code 与 Claude Desktop 支持按官方原生模型槽位（Haiku 5.5 / Sonnet 5.5 / Opus 5.5 / Fable 5.2）映射：默认仅 Haiku 槽位映射到聚合默认模型，其余槽位默认「官方原生模型（不映射）」，每个槽位下拉可直接选择不映射或指定池内模型（Claude Code 写入/移除对应环境变量，Claude Desktop 只发布已映射槽位的 `claude-*` 原生家族 ID）；Codex / Antigravity 可配置上下文上限（默认 1,000,000 tokens；Antigravity 输出上限固定 1M）。四个 Agent 都采用 Tierbend 整体代理：接入后流量统一走本机网关。Codex 保留 ChatGPT 官方登录并把 `openai_base_url` 指向本机 `/v1`，模型目录合并官方缓存模型与池内路由别名（`model_catalog_json`）；官方模型请求凭官方 token 原样直接转发到 ChatGPT 后端（优先走配置的本地代理，代理不可用时回退直连；代理探测结果按 TTL 缓存、代理不可用时负缓存 30 秒，请求失败/超时/代理拒绝立即清缓存重探并合并并发探测，避免每次请求都探测也避免长期不探测；官方 SSE 缺失 Content-Type 时按 SSE 桥接并补齐响应头；不进入池子调度，但请求日志保留为 `codex-official` 且额度权重/成本为 0），池内模型进入池子调度（出站前清理 Codex 携带的 `stream_options` 与 `previous_response_id`，避免 portable routing 405/400），`default_subagent_model` 为所选池内模型。Claude Code 兼容 `/v1/messages/count_tokens` 与 Fable 环境变量；Claude Desktop 写入安全的 `inferenceModels` 并映射回池内别名；Antigravity 使用 OpenAI 兼容网关（根地址 + `/v1/chat/completions` + models 表，模型表写入 `maxTokens`/`maxOutputTokens`）。另外三个 Agent 的官方登录不经过 Tierbend：需要官方直连时关闭接入恢复原配置。点击开关先弹出确认框，展示将新建/修改/恢复的文件、增删行数与脱敏 diff；确认后才写入，停用时同样先预览。接入后若用户又改过客户端文件，停用会拒绝覆盖并提示「强制恢复」。保存配置时若 Agent 已接入会自动弹出重新写入预览。唯一 API 地址与默认模型在「配置」页查看。
- **配置**（原设置）：提供「接口配置」表单（监听地址、端口、客户端 API Key、默认模型；监听地址/端口保存后需重启 Tierbend 生效，Key 与默认模型即时生效）、「本地代理」表单（模式、本地代理地址、候选代理、探测端口、缓存/失败重探/超时；Codex 官方转发优先走此代理）与运行信息（监听、API 入口、默认模型、客户端密钥复制、调度策略、同步模式、配置文件路径、日志留存默认 30 天）。资源池进度当前只按各 API 已用百分比的算术平均计算，后续再考虑精准额度适配。
- **数据刷新**：打开页面时加载一次；停留期间每 5 分钟自动刷新。右上角为圆形刷新图标按钮（点击时旋转，不显示时间文字）；刷新只重新拉取接口数据并就地更新内容槽位（额度进度、用量统计、日志/明细、供应商与 Agent 列表），不整页重绘、不重置滚动位置、不销毁展开状态。点击 KPI 卡片或额度卡片也可手动刷新并重查实时额度。
- **成本口径**：成本按本地 `pricing` 静态单价估算，总览 KPI、拆解表与日志表头均带「估算」标记，不代表上游账单；单价可在「配置 → 本地计价」调整。
- **额度展示**：OpenCode Go 显示 5 小时/周/月百分比进度；DeepSeek（基址含 `api.deepseek.com` 且未显式配置 `usage_url`）自动查询 `/user/balance` 显示「账户余额」（或显式 `usage_url` 返回余额结构时按余额渲染），不伪造百分比进度条。

### 首次使用与帮助
- 全新空库第一次打开「用量」会显示「三步开始使用 Tierbend」卡片：配置供应商与账号 → 接入 Agent（带 API 地址复制）→ 发起请求查看用量；可点「不再显示」并记在浏览器本地，有请求后自动消失。没有任何启用账号时会醒目提示并直达供应商页；请求日志空态也提供跳转按钮。
- 托盘右键菜单的账号剩余/分区与统一池剩余在存在实时额度缓存时复用调度同一套计算（标明「实时口径」），否则回退周期预算；关闭窗口收起到托盘时托盘 tooltip 会提示「已收起到托盘（右键可退出）」。

## 调度与计量

- 账号并发槽、RPM/TPM 令牌桶、429/5xx 冷却与故障转移；401 自动停用并持久化到 SQLite；面板更换 Key（解析出的 Key 变化）保存后，因 401/未配置密钥被停用的账号会自动恢复（手动停用与额度耗尽不会自动恢复）。
- 入站请求体支持 `Content-Encoding: zstd / gzip / deflate / br`（新版 Codex Desktop 默认 zstd 压缩 `/v1/responses` 请求体），解压后仍受 `server.max_body_mb` 限制。入站协议（Anthropic Messages / OpenAI Responses / OpenAI Chat）由 Tierbend 按客户端自动转换到供应商配置的上游 `wire` 格式。池内 `wire: responses` 出站请求会统一清理 `stream_options` 与 `previous_response_id`（Codex 携带时 OpenCode Go 等 portable routing 会报 405/400；池内切换账号/供应商时跨上游响应 ID 无意义，客户端保留完整 `input`）。
- 请求体缺少 `model` 时，`/v1/responses` 与 `/v1/chat/completions` 回落到默认模型（`server.default_model` 或第一条路由）；出站 `wire: chat` 翻译失败按一次失败尝试记录并继续故障转移（后续 `wire: responses` 候选可直通成功），全部失败才返回 400。
- 请求级覆盖：`x-pool-account: <账号名>` 只允许该账号、`x-pool-provider: <供应商名>` 只允许该供应商（必须在当前模型路由内，否则 400）；未知模型仍返回 404 与可用模型列表。
- 调度策略：`tiered`（默认，三层百分比额度调度，见下）、`progress`（按实时/本地额度相对周期时间的差值补落后池）、`quota`（优先剩余额度比例最高）、`least_busy`、`priority`、`round_robin`；`RouteTarget.weight` 参与有效并发容量计算。
- **三层百分比调度（`strategy: tiered`）**：
  - 所有套餐额度统一换算成**剩余百分比**（积分/货币/直接百分比都先归一到 0–100%）；不使用 `token × 单价` 的本地估算作为调度依据，本地计费只保留在用量统计与页面展示。
  - 每层分数 = `1 + 时间进度 − 已用比例`（范围 0..2，等价于 `1 − 超出进度`）：**落后时间进度/超出进度越小的账号分数越高**，优先调度；新购入账号（剩余多但时间进度很小、实际已超前）不会因“剩余%/天”数值高而独占流量；5 小时层同样按相对时间进度计算。
  - 三层顺序：月度层（M）→ 周度层（W）→ 5 小时层（H）；任一已配置窗口 100%/rate-limited 即整体 hard 不参与调度；被上层排除的账号不进入后续层计算。
  - 6% 防偏斜：当前层最高分 `S_max`，`S >= 0.94 × S_max` 的账号全部进入同步池，池内按当前空闲并发/负载与最近使用轮转，不总压着第一名。
  - 每 API/账号并发槽位 `max_concurrency` 默认 **3**，范围 **1–6**（供应商弹窗滑杆），是**软上限**：调度优先选择 `active < max_concurrency` 的空闲槽位账号；当路由候选全部达到软上限时仍允许继续溢出加并发（决策串记 `soft_cap=overflow`，仍受健康、额度与 RPM/TPM 约束），槽位释放后自动恢复正常参与。
  - 无实时百分比窗口的账号（未提供 usage 接口或只有余额）不参与三层百分比评分，仅在三层都没有实时窗口候选时进入兜底池按负载轮转；余额类窗口仍需配置预算才能百分比化。
  - 免费/未计量账号（未配 `quota` 或费用为 0）优先打满其并发槽位/RPM/TPM；饱和或 429 后同一请求立即溢出到付费三层，不在免费槽位上等待。
- **额度探测缓存与节流**：`quota_live` 配置（默认：正常 TTL 300s、紧急 TTL 60s、最小间隔 30s、失败退避 30s→600s、单次探测超时 6.0s、全局每分钟 30 次）。调度热路径只读缓存：冷启动等待首轮探测，已有缓存过期时后台单飞刷新；临近阈值/重置进入紧急 TTL；窗口 `reset_at` 到点由每 30s 检查器触发一次刷新；429 时强制刷新该账号；`/api/quota?refresh=1` 为手动强制刷新；连续页面刷新命中缓存不重复请求上游。
- **错误多信号分类**：同一个 HTTP 429 在不同上游可能分别表示套餐窗口耗尽、瞬时限流或余额不足，不能只看状态码。按 `HTTP 状态 + 结构化 error code/正文 + Retry-After + 实时窗口` 分类：`GoUsageLimitError/resets in` 与实时窗口 100% 判额度耗尽（记录窗口与重置时间）、`rate_limit_exceeded/too many requests/RPM/TPM` 判瞬时限流（短冷却）、402/`Insufficient Balance/insufficient_quota` 判余额不足、401 摘除账号；无法确认的 429 按短冷却瞬时限流处理并触发窗口探测。
- 决策可解释：每次请求的选区原因写入响应头 `x-tierbend-reason` 与请求记录 `decision`（含策略、账号、额度区、是否实时额度、是否亲和/重排/覆盖），请求日志与 CSV 导出均包含。
- 子智能体亲和绑定；压缩轮留在原账号吃缓存，成功后下一条请求一次性重排绑定。
- 额度感知：`hard_floor` 硬保留线（池级默认剩余 2%，低于即停止调度该账号）；可在配置页「额度阈值」修改池级硬阈值，或按账号在供应商额度设置里单独覆盖；`below_floor: reject|emergency`；`sync: pace` 按周期节奏挑最落后池子。
- 免费/未计量通道（未配 `quota` 的账号）不占付费份额，`free_first` 优先用，限速满时溢出到计费账号。
- 重复密钥识别：若多个账号解析出同一个 API Key，`/api/overview` 返回 `warnings.duplicate_keys`，供应商页显示黄色提示，并在月度进度池里只计一次容量；不同 Key 共享同一套餐额度的情况无法自动识别，请手动合并账号或只保留一个参与额度计量的 Key。
- 实时额度探测：`/api/quota` 对 OpenCode Go 账号调用 `https://opencode.ai/zen/go/v1/usage`（仅 `Authorization: Bearer`，逐窗口防御解析，保留原始 `resetsAt` 供小数天/小时计算）；DeepSeek 调用 `/user/balance`；供应商可通过 `usage_url` 显式指定用量接口（仅允许 `https://` 或回环地址 `http://`）。读取失败时该卡片显示原因并回退本地配置周期预算，不阻塞页面其它区域的加载。
- 预设目录：`presets.yaml` 已扩展到 **18 家**，包含 OpenAI/Anthropic 双协议端点、请求协议建议、额度/余额查询端点与认证方式说明（OpenCode Go、DeepSeek、智谱、Kimi、MiniMax、SiliconFlow、OpenRouter、StepFun、小米 MiMo、火山方舟、Ollama Cloud、PPIO、千问、Novita、Command Code 等）；来源在文件内逐条标注，未实测端点明确 `verified: false`。
- 双协议请求格式与入站入口：
  - OpenAI Responses：`POST {openai_responses_base}/responses`，`Authorization: Bearer <key>`，JSON `{model, input, stream?, tools?, reasoning?}`；Tierbend 入站 `POST /v1/responses`。
  - OpenAI Chat Completions：`POST {openai_chat_base}/chat/completions`，`Authorization: Bearer <key>`，JSON `{model, messages, stream?, max_tokens?}`；Tierbend 入站 `POST /v1/chat/completions`（或配置 `wire: chat` 由代理翻译出站）。
  - Anthropic Messages：`POST {anthropic_base}/v1/messages`，`x-api-key: <key>` + `anthropic-version: 2023-06-01`（或供应商要求的鉴权头），JSON `{model, max_tokens, messages, system?, tools?, stream?}`；Tierbend 入站 `POST /v1/messages`，`wire: responses|chat` 上游由翻译层双向转换。
- 请求尝试链：每条请求记录保存所有失败尝试与最终尝试（账号、供应商、上游模型、状态、原因、耗时），请求日志可展开「尝试链」；成本估算口径与 CSV 导出（`/api/requests?format=csv`）共用同一份明细。
- 本地请求统计：只记录经过本代理 `/v1` 的请求；`tierbend.db` 为空时页面会提示到「Agent」打开开关或通过 `/v1` 发送请求，不会凭空生成数据。
- 归一化计量与成本：同一套 token 口径同时计算
  - `cost`：按 `pricing.models/default` 每百万 token 单价（`pricing.currency` / `currency_symbol`）算出的请求成本与总成本；
  - `weighted_units`：`cost × account.quota.model_multipliers[model]` 的归一化额度点，用于额度进度与校准；
  - 新增输入 = `input_tokens - cache_read - cache_create`（`input_includes_cache: true` 时）；思考 token 计入输出，不重复加。
  - 思考强度（`reasoning_effort`）：供应商可声明 `reasoning_effort_levels`（`none/minimal/low/medium/high/xhigh/max/ultra` 的任意子集）。请求档位映射到不低于请求的最近原生档位（超出最高取最高）；`supports_reasoning_effort: false` 不发送档位；显式关闭（off/disabled/none）仅在上游声明 `none` 时发 `none`；未声明档位时原样透传（`xhigh`/`max` 不再被压成 high）。Claude 路由、Responses 与 Chat 出站共用同一套钳制；Codex 模型目录按每个模型路由目标的供应商档位生成 `supported_reasoning_levels` 与 `default_reasoning_level`（未声明回退 low/high/max）。
  - `POST /api/quota/observe` 上报上游已用读数后按过原点最小二乘拟合校准系数 `k`。

## Agent 接入脚本（配置化）

每个 Agent 就是 `agents/*.yaml` 一份清单：声明协议、Logo、默认模板变量与目标文件写入字段。新增 Agent 只需加一个 YAML，不改 Rust 代码。程序优先读取 `config.yaml` 同目录的 `agents/`，缺失时使用内嵌的四份清单。

```yaml
id: codex
name: Codex
protocol: responses
logo: codex.svg
base: v1
config_fields: [context_window]
targets:
  - path: "{home}/.codex/config.toml"
    format: toml
    unset:
      - model_provider
      - model_providers.tierbend
      - features.multi_agent_v2
    set:
      openai_base_url: "{v1_url}"
      model_catalog_json: "{catalog_path}"
      agents.default_subagent_model: "{default_model}"
  - path: "{home}/.codex/tierbend-model-catalog.json"
    format: codex_catalog
```

- 模板变量：`{root_url}`、`{v1_url}`、`{base_url}`、`{catalog_path}`、`{api_key}`、`{default_model}`、`{haiku_model}`、`{sonnet_model}`、`{opus_model}`、`{fable_model}`、`{context_window}`、`{max_output_tokens}`、`{home}`、`{config_dir}`、`{localappdata}`、`{appdata}`。
- 格式支持 `json`（点路径写入 + `append_unique` + `unset` + 条件 `cleanup`）、`toml`（`toml_edit` 保留注释与其他表，支持 `unset` 清理旧字段/表与条件 `cleanup`）、`env`、`codex_catalog`（合并官方缓存与当前聚合池内模型生成 `ModelsResponse` 目录）。
- Codex 接入（Tierbend 整体代理 + 官方请求直接转发）：
  - 顶层 `model` 与 `~/.codex/auth.json` 的 ChatGPT/Codex 官方登录保持不变；`openai_base_url` 指向本机 `{v1_url}`（自定义聚合为 `/agg/<id>/v1`），Codex 仍认为自己在用官方 provider。
  - `model_catalog_json` 指向 `~/.codex/tierbend-model-catalog.json`：合并官方缓存模型（`~/.codex/models_cache*.json`）与当前聚合池内路由别名，池内条目默认模型排第一、默认上下文 1,000,000（可由 Agent 页面配置），所有行 `multi_agent_version = "v1"`；同时移除 `[features] multi_agent_v2`，避免跨供应商子智能体任务加密不兼容。`[agents] default_subagent_model` 设为所选池内模型（Agent 配置里的模型下拉即子智能体模型）。
  - 请求分发：Tierbend `/v1/responses`（及 `/v1/responses/compact`、`/v1/models`）识别携带 Codex 官方 token（与 `~/.codex/auth.json` 的 `tokens.access_token` 一致）的请求；模型名不是池内路由别名时，原样转发到 ChatGPT 官方 Codex 后端（`https://chatgpt.com/backend-api/codex`，保留官方鉴权头、补 `chatgpt-account-id`，对官方缺失 Content-Type 的 SSE 响应补齐标准 SSE 头并桥接事件流），不进入池子调度；官方请求保留到请求日志（provider `codex-official`、path `official`、账号为空、额度权重/成本 0，不参与池内额度统计）。模型名是池内路由别名时进入池子调度。其它客户端继续用 `server.client_keys` 访问 `/v1`，本机客户端 Key 不能借道访问官方模型。
  - 接入/更新后需完全退出并重启 Codex 桌面版（目录只在启动时读取，TUI 需重启守护进程）；已接入用户可点 Agent 卡片「重新写入配置」。`TIERBEND_CODEX_OFFICIAL_BASE` 可在测试中改官方上游基址。
- Agent 页面配置弹窗通过 `PUT /api/agents/{id}/config` 保存 `model` / `aggregation` / Claude 槽位映射（`haiku_model`、`sonnet_model`、`opus_model`、`fable_model`，支持 `__default__` 跟随默认、`__official__` 官方原生模型不映射；默认仅 Haiku 跟随默认，其余不映射；Claude Code 写入 `ANTHROPIC_DEFAULT_*_MODEL` 与 `ANTHROPIC_SMALL_FAST_MODEL`，Claude Desktop 的 `inferenceModels` 默认使用 `claude-haiku-*`，显式映射到其他槽位时使用对应官方原生家族 ID）/ `context_window`（Codex、Antigravity，默认 `1,000,000`，范围 `1024–10,000,000`；Antigravity 写入 `maxTokens`，`maxOutputTokens` 固定 `1,000,000`；Codex 写入模型目录池内条目的 `context_window`/`max_context_window`）。
- 接口与本地代理配置 API：`PUT /api/config` 保存 `server.host`、`server.port`、`client_keys` 与 `default_model`（`host/port` 返回 `restart_required`，Key/默认模型热生效）；`PUT /api/network` 保存本地代理模式/地址/候选/端口/探测缓存（`probe_ttl_seconds` 可用缓存、`probe_failure_ttl_seconds` 失败短缓存、`probe_timeout_seconds`）。聚合配置 `accounts` 可按供应商保存进入聚合的账号子集（未出现该供应商键表示包含其全部账号）；请求级 `x-pool-account` 也必须在当前聚合账号范围内。
- 启用前先经 `/api/agents/{id}/enable` 预览（不写盘），带 `confirm: true` 才写入；停用同理先预览。写入前的目标文件原文快照保存在 `<配置目录>/.tierbend/agents.json`（Unix 权限 600），同时记录写入后内容哈希；停用时若发现文件在接入后被修改，默认拒绝恢复以免覆盖用户修改，需 `force: true` 强制恢复。测试/演示可用 `TIERBEND_HOME`、`TIERBEND_LOCALAPPDATA`、`TIERBEND_APPDATA` 把目标根目录指向临时目录，不碰真实客户端配置；四份内置清单都已在临时目录做过注入/恢复测试。

### 关于「官方账号额度给别的 Agent 用」与模型映射

- CC Switch 的聚合只服务 Claude Code / Claude Desktop / Codex / Antigravity，且：ChatGPT 套餐额度只能在 Codex 作官方默认源（不能当普通聚合成员），或经 Codex OAuth 反向代理给 Claude Code 用（逆向 OAuth，有条款风险）；Antigravity 官方卡不能进聚合，只接受同协议 API Key 卡；Claude 官方订阅明确不支持聚合。
- 模型映射/别名是客户端限制，不是模型厂商限制：Claude Desktop 只认 `claude-sonnet-*` / `claude-opus-*` / `claude-haiku-*` 角色 ID；Codex 需要 `model_catalog_json` 才能在 `/model` 列第三方模型（当前合并官方缓存模型与池内模型）；Antigravity 聚合只收同协议成员。Tierbend 只有一个 `/v1` 模型入口，模型别名在本机池统一解析；客户端传入什么协议由 Tierbend 适配到上游 `wire`。
- 因此聚合源设计保持「供应商 = 协议 + 地址 + 鉴权；账号 = API Key + 额度/限额/代理」；聚合池不再接受官方订阅账号（OAuth 登录）进入，只支持 API Key 供应商账号。
- 共享同一套餐额度的多个 Key 会被当作多个额度池重复计数；Tierbend 不做自动识别/去重，请把共享额度的 Key 合并为同一账号下的并发配置，或只保留一个 Key 参与 `quota` 计量。免费/无限 Key 不配 `quota` 即可，不进付费进度分母。

## 配置与测试

样例见 `assets/default-config.yaml`；预设目录见 `presets.yaml`（18 家预设按分类与关键词检索，添加供应商弹窗自动预填协议/地址/鉴权/模型列表）。仓库测试：

```bash
cargo test                      # 桌面 + 全部测试
cargo test --no-default-features # 仅 CLI/库，构建更快
```

当前测试基线（v0.3.42）：**143 项全绿**（71 个单元测试 + 72 个端到端集成测试）。覆盖：配置与密钥安全默认值、入站协议转换与流式/WebSocket、故障转移与冷却、亲和与压缩迁移、三层百分比调度与并发软上限、实时额度探测缓存与错误分类、供应商/聚合/Agent 配置 API、18 个 Agent 注入与恢复、Codex 官方转发与模型目录、Claude 槽位与 `count_tokens`、压缩请求体、官方额度 API、中英双语界面等。

## 当前边界

- 聚合池只接受 API Key 供应商账号：官方订阅账号（ChatGPT/Claude/Copilot 等 OAuth 登录）不支持配置进入，配置中出现未定义的登录字段会被 schema 拒绝；面板新增账号必须提供 `api_key` 或 `api_key_env`，环境中未解析到 Key 的账号保持停用、不进入调度。
- Claude Desktop / Antigravity 的注入清单为实验性，配置结构来自 CC Switch 的公开实现/文档核对；注入/恢复逻辑在临时目录中通过自动化测试。Codex 整体代理注入（`openai_base_url` + `model_catalog_json` 合并官方缓存与池内模型）与官方请求直接转发用假官方上游集成测试验证（含官方 JSON/SSE/`/models`、`chatgpt-account-id` 补全、官方请求保留为 `codex-official` 日志（账号/权重 0，不参与池内额度）、池内别名调度、本机 Key 不能借道）；官方请求转发由假官方上游集成测试覆盖（HTTP/SSE/WebSocket 事件流与官方日志落库）。Claude Code / Claude Desktop / Antigravity 不提供可由 Tierbend 读取的官方登录凭据转发路径，需要官方直连时关闭接入恢复原配置。
- 管理 API（`/api/*`）强制面板口令；并校验 Host 必须为本机回环 / IP 字面量 / 配置的 host，Origin 若存在必须同源，`Sec-Fetch-Site` 为跨站时拒绝，防本地网页 CSRF 与 DNS rebinding。`/` 静态控制台与 `/healthz` 保持可访问，`/v1` 仍由 `server.client_keys` 保护。
- 请求日志默认留存 30 天（`server.log_retention_days`，0 表示永久），启动时自动清理过期记录；也可在设置页手动清理或导出 CSV。
- 桌面与 `serve` 启动时会在 `<配置目录>/.tierbend/tierbend.lock` 获取运行锁，同一配置目录只允许一个实例；桌面端第二实例会弹出「已在运行，请查看系统托盘」并退出（不重复开窗）；先同步绑定端口，绑定失败直接退出。
- 程序入口：`dist/Tierbend.exe`（0.3.42，release GUI 二进制，直接双击启动）；本轮起先不生成安装包/便携压缩包。
- 托盘菜单每 15 秒刷新；修改配置或 Agent 开关后无需重启服务，客户端是否需要重启取决于各 Agent 自身（Claude Code 立即生效，Codex / Desktop / Antigravity 需重启）。
- 本仓库为 Rust 版 Tierbend。
