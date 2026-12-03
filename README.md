# DBX OPC UA 插件

参考 [DBX 插件开发文档](https://dbxio.com/cn/docs/plugin-development) 实现的 **OPC UA 客户端读写插件**：连接 OPC UA 服务器 / PLC、浏览地址空间、读取与写入节点值。

- 后端：Rust + [`async-opcua`](https://crates.io/crates/async-opcua)（纯 Rust，无需 OpenSSL），自行实现 DBX Sidecar Protocol v1（文档允许用任意语言实现该协议）
- 前端：沙箱工作台（原生 HTML/CSS/JS，classic script），仅通过 `window.dbxPlugin` Host Bridge 通信
- 传输：`stdio-jsonl`，JSON-RPC 2.0（stdout 只输出协议消息，日志走 stderr）
- MCP：`mcp` contribution + `mcp/tools` / `mcp/call` 向内置 Agent 与外部 `dbx` MCP 服务器暴露 OPC UA 工具（工作台本身不内嵌 AI 入口，AI 一律走 DBX 的 AI 面板）
- 多设备：插件自管设备表（多个 IP/端口/凭据），MCP 工具 `add_device` / `configure_device` / `list_devices` 等可创建、配置、连接设备，读写工具带 `device_id` 指向任意设备；不依赖 DBX 连接中心

> 功能范围：**连接 + 地址空间浏览 + 读 + 写**。未包含方法调用（Call）、订阅监控（Subscription）、历史读数（HistoryRead）。安全策略仅 `None`（匿名或用户名/密码）。最低运行环境：DBX ≥ 0.6.60、Host API `^1.4.0`。

## 目录结构

```
dbx-plugin-opcua/
├── manifest.json              # 插件契约：身份、权限、入口、contributions
├── dbx-plugin.toml            # 包描述符（schema_version / backend / package.include）
├── assets/                    # plugin.svg（官方 OPC UA wordmark，512×512）
├── ui/                        # 沙箱工作台（index.html、styles.css、app.js、icon.svg）
├── backend/                   # Rust sidecar（Cargo.toml、src/main.rs）
├── scripts/                   # build-store-candidate.mjs（生成商店候选元数据）
├── store/                     # 上架 DBX Store 用的材料（publisher 记录、候选元数据、PR 正文）
├── .github/workflows/         # plugin-release.yml（上游 reusable workflow，产出多平台包）
├── LICENSE                    # MIT
└── dist/                      # 打包输出（不提交 Git）
```

### 图标

图标直接用 OPC UA 官方素材，与 `dbx-plugin-modbus` 保持一致（宿主支持 SVG 图标）：

- `assets/plugin.svg`（512×512）：官方 wordmark SVG，`manifest.json` 的根节点 `icon`、
  connection-provider 与 workbench 的 `icon` 都指向它；商店候选元数据的 `icon` 指向仓库同路径文件。
- `ui/icon.svg`：同一份 SVG，但 `viewBox` 收到 `24 204 464 104`（wordmark 实际占位），
  供工作台标题栏按 96×22 显示。官方图是 4.48:1 的横条，套进 36px 方框里只剩约 7px 高，
  所以标题栏用宽幅 lockup 而不是方块。

来源是 `dbx-official-center-only-svg/dbx-opcua-official-center-only.svg`（512 画布里居中放一张
448×100 的透明 PNG，带 `feDropShadow`）。

> 之前两版自绘图标（渐变底板 + OPC/UA 字样）已弃用，相关脚本保留为备用工具：
> `scripts/official_icon.py`（从官方 SVG 生成带底板的 PNG，深色侧栏下更安全）、
> `scripts/draw_icon.py`（纯几何 SDF 绘制，不依赖官方素材）、`scripts/refit_icons.py --check`
> （量图形在画布中的占比）。若哪天宿主不支持 SVG，用 `official_icon.py` 生成 PNG 并把
> `manifest.json` 里的三处 `.svg` 改回 `.png` 即可。

历史：最初是浅底横排 "OPC UA" 文字（只占板高 1/3，小尺寸又小又糊），已全部被这一版替代。

## 打包

使用官方 CLI（Node 包，内含预编译二进制）：

```bash
npm install --global @dbx-app/plugin-cli
dbx-plugin package .                     # 为当前平台构建并打包
dbx-plugin package . --target windows-x64 --output-dir dist
```

产物（未签名审核候选包）：

```
dist/io.github.yuzhi.opcua-0.3.3-<target>.dbxp
dist/io.github.yuzhi.opcua-0.3.3-<target>.artifact.json
```

### 升级版本号（必须三处同步）

后端 sidecar 在 `plugin/initialize` 时会上报身份 `id/version`，宿主要求它与 `manifest.json` 完全一致，
否则启动即报 `Plugin backend identity '<id>/<old>' does not match manifest '<id>/<new>'`。

1. `manifest.json`：`version` 与 `source`（`.../tree/vX.Y.Z`）；
2. `backend/Cargo.toml`：`version` —— `src/main.rs` 里 `PLUGIN_VERSION` 用的是
   `env!("CARGO_PKG_VERSION")`，改这里即可，不要再手写常量；
3. `backend/Cargo.lock`：CLI 以 `--locked` 构建，不同步会报 `cannot update the lock file`。

`store/candidates/*.json` 的 `version` / `icon` / `source` 由 `scripts/build-store-candidate.mjs` 生成。

### 版本命名规范（vx.x.x 用在哪、不用在哪）

| 位置 | 格式 | 原因 |
|------|------|------|
| `manifest.json` / `Cargo.toml` / `Cargo.lock` / 包内元数据 | `X.Y.Z` | 纯 semver。宿主启动时校验 sidecar 上报的身份与 manifest 完全一致，Cargo 也不接受 `v` 前缀，**这里带 `v` 会直接启动失败** |
| Git 标签、Release 标题、`.dbx-store.json` 的 `releaseNotes` 首行 | `vX.Y.Z` | 面向人的展示名 |
| 产物文件名（`.dbxp` / `.artifact.json`） | `<plugin-id>-X.Y.Z-<target>.dbxp` | `dbx-plugin` CLI 默认命名，**不要改名**：商店候选 URL 与签名工作流的逐字节校验都按这个名字生成 |

即：包内与产物一律 `0.3.3`，凡是「说给人听」的地方统一 `v0.3.3`。

本地安装测试：在 DBX 插件中心开启「允许安装未签名开发包」后安装该 `.dbxp`。

> CLI 会**自动为当前主机平台构建 Rust sidecar** 并放入包内 `bin/`，因此不需要手工 `cargo build` 再拷贝。
>
> 打包时 CLI 还会**自动改写包内 manifest 的 `entrypoints.backend.executable`**，指向该平台的实际路径（例如 Windows 包内为 `bin/windows-x64/dbx-plugin-opcua.exe`）。因此源码里的 `manifest.json` 保持通用路径 `bin/dbx-plugin-opcua` 即可，无需为每个平台维护一份 manifest。

## 多平台支持

官方文档要求：**包含原生 Sidecar 的插件需按操作系统和 CPU 架构分别构建**，不存在一个跨平台的通用包（只有纯前端插件才能打 `universal` 包）。

因此多平台通过 CI 实现：`.github/workflows/plugin-release.yml` 复用上游的 `t8y2/dbx/.github/workflows/plugin-release-reusable.yml`（pin 到 commit SHA，不用 `@plugin-sdk-v1` —— 该 ref 在上游并不存在），**按目标平台各构建一个 `.dbxp`**，随 Release 发布：

| 平台 | target |
|------|--------|
| Windows x64 | `windows-x64` |
| Linux x64 | `linux-x64` |
| Linux ARM64 | `linux-arm64` |
| macOS Intel | `darwin-x64` |
| macOS Apple Silicon | `darwin-arm64` |

（上表即上游 reusable workflow 的默认 `build-matrix`；本仓库未覆盖它。）

Release 需包含：每个平台的 `.dbxp` + 对应 `.artifact.json` + 汇总的 `release-candidates.json` + Release Notes 与源码 Tag。**不要把 `.dbxp` 提交进 Git 历史。**

### 发布流程：打 tag 就等于发 Release

```bash
# 1. 先按上面的表格把三处版本号改成 X.Y.Z
git commit -am "chore: bump to X.Y.Z"
git tag -a vX.Y.Z -m "vX.Y.Z"
git push origin main --follow-tags      # 推 tag 即触发
```

推送 `v*` tag 后，workflow 的 `ensure-release` job 会先用 `gh release create`
把 Release 建好，随后 `release` job 调用上游 reusable workflow，把 5 个平台的
`.dbxp` + `.artifact.json` + `release-candidates.json` 传上去。在网页上手动
发布 Release（`release: published`）走的是同一条链路，只是跳过 `ensure-release`。

> **为什么以前打 tag 不会自动发 Release**：GitHub 里 tag 和 Release 是两个独立对象。
> 这个工作流原来只监听 `release: published`，而 `git push --tags` 只会创建 tag，
> 永远不产生 release 事件，所以 CI 一次都不会跑。也**不要**改成"另开一个工作流监听
> release 事件"：用默认 `GITHUB_TOKEN` 创建 Release 所产生的事件不会触发新的工作流
> 运行（防递归），链路会断在这里。因此把"建 Release"放进同一个工作流当独立 job，
> 再让打包 job `needs` 它。

在本机只打当前平台包（例如 Windows）：

```bash
dbx-plugin package . --target windows-x64
```

> 离线环境：若无法访问 crates.io，可加 `CARGO_NET_OFFLINE=true`（依赖需已缓存）。

## 上架官方商店（DBX Store）

官方目录仓库：[t8y2/dbx-store](https://github.com/t8y2/dbx-store)（规范见其 `README.zh-CN.md` 与 `CONTRIBUTING.md`）。插件源码与未签名候选 Release **留在本仓库**，商店只收目录元数据，`.dbxp` 二进制不能提交进 Git。

### 1. 发布未签名候选包

```bash
git tag v0.2.0 && git push origin v0.2.0
```

在 GitHub 上发布该 Tag 的 Release，`plugin-release.yml` 会自动为 5 个平台各构建一个 `.dbxp`，并把包与汇总的 `release-candidates.json` 上传到该 Release。

### 2. 生成候选元数据

```bash
# 仅本地已构建的平台（默认读取 dist/*.artifact.json）
node scripts/build-store-candidate.mjs --repo bobocha214/dbx-plugin-opcua --tag v0.2.0

# Release 已发布、拿到全部平台后（下载 Release 里的 release-candidates.json）
node scripts/build-store-candidate.mjs --repo bobocha214/dbx-plugin-opcua --tag v0.2.0 \
  --release-candidates ./release-candidates.json
```

脚本从**真实构建产物**读取 SHA-256 与大小写入 `store/candidates/io.github.yuzhi.opcua.json`，不要手抄这两个值——签名工作流会逐字节比对，不一致直接拒绝。重新打包后哈希会变，必须重新生成。

> 汇总文件不会自动识别：只有显式传 `--release-candidates` 才会使用。因为一份与实际上传字节不符的陈旧清单会 pin 错哈希。

商店展示文案（name / description / tags / license / localizations / releaseNotes）取自 `.dbx-store.json`——这也是商店同步器读取的同一份元数据。要改文案就改那里再重跑脚本，不要直接手改 `store/candidates/*.json`（下次生成会被覆盖）。

> `store/make-candidate.mjs` 是功能等价的早期脚本，但它**必须**传 `--release-candidates`（只适用于 Release 已发布之后）。本地打包完就想生成候选时用 `scripts/` 下这个。

### 3. 提交 catalog PR

fork `t8y2/dbx-store`，在 PR 中加入两个文件（**只加这两个**）：

| 本仓库文件 | 放到 dbx-store 的 |
|---|---|
| `store/publishers/yuzhi.json` | `publishers/yuzhi.json` |
| `store/candidates/io.github.yuzhi.opcua.json` | `candidates/io.github.yuzhi.opcua.json` |

PR 正文用 `store/PULL_REQUEST.md`（含 capabilities、permissions、data access、network access、native sidecar behavior）。

- CI 在签名完成前**保持红色**（`open candidate(s) awaiting DBX Store signing`），这是设计如此，不要去修。
- 维护者会在 PR 下评论 `/sign` 触发受保护签名工作流，它把最终 `plugins/<id>.json` 与 `catalog/index.json` 写回同一个 PR，然后由维护者合并。
- 不得提交：`.dbxp` 二进制、插件源码、私钥/Token；不得自填 `verified: true`；候选 URL 不能引用 `dbx-store` 自己的 Release。

### 当前状态

本机只能构建 `windows-x64`（无 Linux/macOS linker，也无法交叉编译），因此仓库里的候选元数据目前**只含 windows-x64**。其余 4 个平台请在 Release 构建完成后，用 `--release-candidates` 重新生成，覆盖 `targets` 后再提交/更新 PR。

## 使用

### 建立连接

新建连接时**只填一个工作区名称**（与 Modbus 插件一致）：`connection-provider` 只声明 `display_name`（`binding: name`），DBX 负责保存这个命名工作区。

OPC UA 主机、端口、用户名、密码与「信任任意证书」都在**工作台顶部的「设备」面板**里配置，存在插件自管的设备表里：

| 设备字段 | 说明 |
|------|------|
| 名称 | 显示名，留空用主机名 |
| 主机 | `192.168.0.10` 或域名（必填） |
| 端口 | 默认 `4840` |
| 用户名 / 密码 | 可选，留空为匿名；密码留空表示「不修改已保存的密码」 |
| 信任任意服务器证书 | 默认关闭，仅内网勾选 |

打开工作台 → 点右上角「设备」→ 填主机/端口 → 「保存并连接」。连接成功后侧车把该设备会话绑定到当前 DBX 连接 id，之后所有 `opcua/*` 调用（浏览/读取/写入）都会自动用这个设备，前端不需要再传地址。

已保存的设备之间切换**点一下列表里的设备名即可**：立刻建会话、刷新地址空间，并按新设备回读点位区；`断开` 只断当前会话，删除才移除配置。只有修改端点/凭据才需要点「保存并连接」——表单有未保存修改时切换会先确认是否丢弃。

> 一台工作区可以保存多台设备（多个 IP）：在「设备」面板左侧列表点选即可切换，切走后旧的会话保留，`删除` 会同时断开会话。
> **设备连不上也能进工作台**：`connection/connect` 只负责打开工作区，服务器可达性单独报在 `connected` 里（最长 8s 的拨号上限）。PLC 断电、IP 写错、证书不受信时页面照常打开，状态条与左侧提示会说明原因，并直接把「设备」面板弹出来改端点——不会因为连不上而卡在「打不开页面」。`connection/test`（测试连接）仍然会如实报错，它问的就是「通不通」。
> 安全边界：宿主返回给 UI 的连接列表是**脱敏的**（形如 `{ id, providerId, name, label }`）。设备密码只存在于侧车进程内存中，既不进设备表文件，也不进任何工具参数。

### 界面布局（三栏）
- **顶部**：状态条。左侧是插件名，右侧是**当前工作区名 + 连接状态**与「设备」按钮；连接由宿主打开工作区时确定，页面不提供切换入口。
- **左**：地址空间树（窄栏，默认 236px），加载三个标准根 `Objects` (`i=85`)、`Types` (`i=86`)、`Views` (`i=87`)；按 `HierarchicalReferences` 前向展开，自动翻页 continuation point。
- **中**：点位区。把左侧树上的 `Variable` 点位**拖动**到这里即加入；拖入 `Object` / `Method` 等非 `Variable` 节点会被拒绝并提示原因。
- **右**：选中点位的详细信息（NodeId / BrowseName / DisplayName / NodeClass）、当前值（可「读取」）、整行写入表单，以及加入/移出点位区。
- 点击左侧树节点或中间点位卡片都能选中该点位，树行与卡片高亮联动，右侧详情随之切换。左侧树没有展开过的点位（例如从 `localStorage` 恢复的）同样可以查看详情。
- **分栏宽度可拖动**：两条分隔条用鼠标拖动即可调整左/中/右三栏宽度（键盘聚焦后 `←` `→` 微调，`Shift` 加速），双击分隔条恢复默认 236 / 302，宽度按面板记在 `localStorage`；面板变窄时中间点位区保底 200px。
- 把点位拖到**右侧详情区**也能直接查看该点位详情。

### 点位区（持续观察 + 就地改写下发）
- 加入点位区的三种方式（只有 `Variable` 可加入）：
  1. **拖拽**：按住树上的点位行拖到中点位区（**只用 pointer 事件实现**：树行 `draggable=false`，
     因为原生 HTML5 拖拽在 WebView2 里会先发 `pointercancel` 掐断拖拽、而它自己的 `drop` 又不送达，
     两头落空；命中判定用面板矩形而非 `elementFromPoint`；无 `PointerEvent` 的环境自动退回鼠标事件）；
  2. **＋ 按钮**：树上 `Variable` 行右侧常驻的「＋」；
  3. **双击**树上 `Variable` 行，或右侧详情点「加入点位区」。
- 观察：点「▶ 持续观察」，按 200ms / 500ms / 1s / 2s / 5s 间隔轮询；走 **`opcua/readMany` 一次批量读**，N 个点只花一次往返。上一轮未返回时自动跳过本轮，避免堆积。
- 改值下发：**点数值**（或卡片上的 ✎）→ 卡片展开一行写入区（整行输入框 + 类型下拉）→ 改完**点「写入」按钮**才 `opcua/write` 下发；回车等同于点按钮，`Esc` / 「取消」放弃。**失焦不再自动写入**（旧行为会在轮询或点击抢走焦点时误下发）。
- 写入过程：按钮变「写入中…」并禁用，成功后关闭写入区、自动回读该点、单元格绿色闪烁；失败保留写入区与已填内容，红色闪烁并提示服务器状态码与原因，可直接改完再点。
- 轮询期间**不会覆盖你正在编辑的卡片**；写入的数据类型由 sidecar 读取该节点的 `DataType` 属性决定（见下节），不依赖本地猜测。
- 点位区按连接 id 存 `localStorage`，切换连接后自动恢复；`×` 移除，「清空」全清。
- 轮询失败会停止观察并提示（常见原因是设备会话未建立，需先在顶栏「设备」里点选一台设备）。

## Sidecar 协议

`plugin/initialize` 握手响应必须包含 `protocolVersion`、`capabilities` 与 `plugin { id, version }`，且 id / version 必须与 `manifest.json` 一致，否则宿主报 `Sidecar identity or protocol does not match manifest`。

| 方法 | 参数 | 说明 |
|------|------|------|
| `plugin/initialize` | `{ host: { protocolVersions } }` | 协议协商与身份上报 |
| `connection/test` | `{ connection }` | 连接表单里没有端点，恒返回「工作区可用」 |
| `connection/connect` | `{ connection }` | 打开命名工作区；无端点时不建会话 |
| `connection/disconnect` | `{ id }` | 释放会话 |
| `device/list` | `{ connectionId? }` | 设备列表 + 各设备连接状态 + 当前绑定的 `active` |
| `device/add` | `{ id, host, port?, username?, password?, trust_insecure? }` | 新增设备（端点在这里配置） |
| `device/configure` | `{ id, ...要改的字段 }` | 修改设备；改完丢弃旧会话 |
| `device/remove` | `{ id }` | 删除设备并断开会话、解绑 |
| `device/connect` | `{ id, connectionId }` | 打开该设备的会话，并绑定到 DBX 连接 id |
| `device/disconnect` | `{ id, connectionId? }` | 断开会话并解绑 |
| `opcua/root` | `{ id }` / `{ connectionId }` | 三个标准根 |
| `opcua/browse` | `{ id, nodeId }` | 子节点列表 |
| `opcua/read` | `{ id, nodeId }` | 读 `Value` |
| `opcua/readMany` | `{ id, nodeIds: [...] }` | 一次读多个 `Value`（监视点轮询用，上限 500） |
| `opcua/write` | `{ id, nodeId, dataType?, value }` | 写标量值，返回 `{ success, status, statusCode, dataType, message }` |
| `mcp/tools` | `{}` | MCP 工具目录（静态，不建会话、不访问 PLC） |
| `mcp/call` | `{ tool, arguments, lifecycle? }` | 执行工具，返回 MCP `CallToolResult`：`{ content:[{type:"text",text}], isError }` |
| `device/list` | `{}` | 列出插件自管设备（含 `connected` 状态，不含密码） |
| `device/add` | `{ id, host, port?, name?, username?, password?, trust_insecure? }` | 新增设备（MCP 走这条） |
| `device/configure` | `{ id, ...待改字段 }` | 修改设备配置（改连接参数会丢弃旧会话） |
| `device/remove` | `{ id }` | 删除设备并断开会话 |

连接 id 同时接受 `id`、`connectionId` 与嵌套 `connection.id`。`nodeIds` 同时接受 `["i=85"]` 与 `[{"nodeId":"i=85"}]`。

### 写入的判定逻辑

写入不是「发出去就算成功」，`opcua/write` 的行为如下：

1. **先用一次读取拿到服务器的事实**：`DataType`（14）、`ValueRank`（15）、`UserAccessLevel`（18）。`ValueRank` 为数组/多维数组时直接报错，不再让服务器回一个含糊的 `BadTypeMismatch`。
2. **类型以服务器为准**：`dataType: "Auto"`（UI 默认）或手动指定的类型只在服务器 `DataType` 是抽象类型/自定义结构时才生效。手动选一个与服务器不一致的类型不会「覆盖」它 —— 那样只会得到 `BadTypeMismatch`。响应里的 `dataTypeSource` 为 `server` 或 `request`。
3. **值的解析对人宽容**：`Boolean` 接受 `true/false`、`1/0`、`yes/no`、`on/off`；数字接受前后空格、单个小数逗号（`1,5`）与 JSON 数字（`value: 12.5`，不限于字符串）；越界会说明是哪一类越界。
4. **状态码即结论**：只有 `Good` 系列才 `success: true`。`BadNotWritable` / `BadUserAccessDenied` / `BadOutOfRange` 等一律 `success: false`，并附中文原因（`message`），UI 用红色显示，不再把失败渲染成「已写入」。
5. **回读校验**：写成功后立即回读，若值没变（只读点位、被 PLC 程序覆盖、服务器忽略写入）会显式提示，而不是假装成功。

### 连接时机

`connection/connect` 打开的是**工作区**：连接表单里没有端点，所以它不再建会话，只返回「工作区已打开」。真正建会话的是工作台的 `device/connect`（以及 MCP 的 `device_id` 路径），它同样会等到 OPC UA 握手（SecureChannel + `CreateSession`）真正完成才返回成功。此前该调用在握手开始前就返回，紧接着发出的第一条读/写请求会概率性失败于 `BadNotConnected: Unable to send request, transport is not connected`；`opcua/*` 方法现在也会等待会话就绪（自动重连窗口内同样适用），超时设为 10s。

## AI 与 MCP 工具

### 工具清单（12 个）

| 工具 | manifest access | 说明 |
|------|-----------------|------|
| `roots` | `read` | 列出 `Objects` / `Types` / `Views` 三个标准根 |
| `browse` | `read` | 子节点，**最多 200 条并标记 `truncated`**；工作台浏览不受此限制 |
| `read` | `read` | 单节点值、类型、状态码与时间戳 |
| `read_many` | `read` | 批量读，最多 500 点 |
| `write` | `write` | 标量写入：`confirm: true` 才下发（先读当前值，写后**回读比对**，结果 `outcome=verified`）；不确认只预览；也可用两阶段 `preview_token`；标 `destructiveHint: true` |
| `write_many` | `write` | 批量标量写入（最多 100 点），`confirm: true` 才逐点下发并逐点回读比对，逐点独立结果 |
| `add_device` | `write` | 新增自管设备（id/name/host/port/username/备注）；**不接受密码或 trust_insecure**；需 `confirm: true` |
| `configure_device` | `write` | 修改非敏感配置；改 host/port/username 会**清除内存中的密码**（需人在界面重填）并丢弃旧会话；需 `confirm: true` |
| `list_devices` | `read` | 列出所有自管设备（不返回密码，只有 `hasPassword`）与连接状态 |
| `remove_device` | `write` | 删除设备、断开会话并解除工作台绑定；需 `confirm: true` |
| `connect_device` | `write` | 主动连接一个自管设备（读写也会按需自动连接）；需 `confirm: true` |
| `disconnect_device` | `write` | 断开会话但保留设备配置；需 `confirm: true` |

只读工具带 `annotations.readOnlyHint: true`，宿主可直接执行；`write` / `write_many` / 设备管理类工具没有该标注，内置 Agent 会逐次请求用户确认，外部 MCP 需要用户在「设置 → MCP → 能力」中提升访问上限并授权。**12 个工具全部声明为 `read` 或 `write`，没有 `full` 级**，所以在 MCP 能力页选择「读写」上限即可授权全部工具（与 Modbus 插件一致）。工具对外名称为 `opcua__<工具名>`，外部 MCP 为 `dbx_opcua__<工具名>`。

### 两种连接模式

读写类工具（`browse` / `read` / `read_many` / `write` / `write_many`）支持两种连接来源，二选一：

1. **DBX 宿主连接**（不传 `device_id`）：`mcp/call` 接受宿主 `lifecycle.connection` 中的连接并校验 `pluginId` / `providerId`。工具参数里不需要地址、用户名或密码。多个连接打开时宿主注入的 `dbx_connection` 必须与绑定连接一致。
2. **插件自管设备**（传 `device_id`）：指向 `add_device` 创建的设备，直接连该设备的 IP/端口，完全不依赖 DBX 宿主，因此也适用于外部 MCP 客户端冷启动、没有宿主连接的场景。

sidecar 给每个会话记录连接身份指纹（host/port/user/secret/trust 开关）。无论是哪种模式，身份变化都会丢弃旧会话重连。

### 多设备管理

插件自管设备表只存**非敏感字段**（id、名称、主机、端口、用户名、信任开关、备注），位于 `<用户数据目录>/dbx-opcua/devices.json`（Windows `%LOCALAPPDATA%\dbx-opcua\`，Unix `$XDG_DATA_HOME/dbx-opcua/` 或 `~/.local/share/dbx-opcua/`），Unix 下目录 0700、文件 0600。没有用户数据目录时只在内存中保留，绝不退回 `/tmp` 之类的共享位置。

**密码不落盘**：它只存在侧车进程内存里，由工作台「设备」面板输入，随 `device/connect` 一起使用；侧车退出即消失。MCP 的 `add_device` / `configure_device` 明确拒绝 `password`、`secret`、`trust_insecure` 参数（传入即报错），凭据不会经过模型提示词、对话历史或外部 MCP 客户端。「信任任意服务器证书」同样只能由人在界面里勾选。

所有会改变状态或发起连接的工具（`add_device` / `configure_device` / `remove_device` / `connect_device` / `disconnect_device`）都需要 `confirm: true`：不确认时只返回 `requiresConfirmation` 与 `target` 摘要，不做任何操作。

典型流程（AI / MCP）：

1. `add_device({ id:"plc1", name:"1 号线", host:"10.0.0.1", port: 4840, username:"opc", confirm:true })` — 新增设备（匿名访问）
2. `list_devices()` — 确认设备与连接状态
3. `read({ device_id:"plc1", node_id:"ns=2;s=Channel1.Temp" })` — 读任意设备的点位
4. `read_many({ device_id:"plc1", node_ids:[...] })` — 批量读
5. `configure_device({ id:"plc1", port:4841, confirm:true })` — 改配置后旧会话自动丢弃
6. `remove_device({ id:"plc1", confirm:true })` — 删除

需要用户名/密码认证的设备，在工作台「设备」面板里保存并连接一次（密码仅内存），MCP 之后用 `device_id` 复用同一台设备即可。`device_id` 只允许字母、数字、下划线、连字符（1–64 字符）。

### 两阶段写入

1. 第一次调用 `write` / `write_many` 只传业务参数（`node_id`+`value`，或 `items:[...]`），返回 `executed:false`、当前值、目标类型与 `preview_token`，**不下发到 PLC**。
2. 第二次用完全相同的业务参数并附 `preview_token` 才真正写入；令牌 5 分钟有效、一次性，连接身份或任一参数变化即作废。
3. 写入后立即回读该点并与写入值比对，`outcome` 只会是 `verified`（回读一致）、`verify_failed`（服务器接受但回读不一致）、`unverified`（回读失败，结果未知）或 `rejected`（服务器返回 Bad）。比对按数据类型进行：整数类型（含 Int64/UInt64）逐位精确比较，Float/Double 用各自精度下的明确容差，Boolean 按真值——不会把 9007199254740993 与 9007199254740992 当成同一个值。网络中断等**结果未知**的场景不会自动重试，提示先用 `read` 核对。
4. `write_many` 逐点独立写入：每点各自回读比对，某点失败不影响其它点，返回 `results:[{ nodeId, outcome, requestedValue, readBack, writeResult }]` 与总体 `verified` / `outcome`。

### 结果治理

结果统一包成 `CallToolResult`；文本超 192 KiB 截断，`password=` / `token=` / `secret=` 等形态会被遮蔽。`preview_token` 与 `hasPassword` 是输出字段，脱敏时保留。

### 工作台不内嵌 AI 入口

工作台只做浏览、读取与写入：不声明 `host.ai`，顶栏没有 AI 按钮，也不注册推荐问题。需要 AI 时直接在 DBX 全局 AI 面板里用自然语言提问，Agent 会通过上面这套 MCP 工具读到同一台设备；工具调用与写入确认都由宿主负责。

## 安全：TLS 与凭据

- **默认校验证书**。工作台「设备」面板里的「信任任意服务器证书（不安全）」开关**默认关闭**。关闭时客户端会按 OPC UA 信任库校验服务器证书（链与主机名）；自签证书的设备需显式勾选该开关，或把服务器证书导入信任库。
- **不再默认信任任何证书**。早期版本硬编码了 `trust_server_certs(true)`，会接受任意服务器证书且端点安全策略由服务器决定（可能协商到明文 `SecurityPolicy#None`），在「用户名 / 密码」认证下凭据可被中间人截获。0.2.0 起已移除该默认行为。
- **客户端密钥**。客户端会生成自签的应用实例密钥对，写入每用户私有目录 `<用户数据目录>/dbx-opcua/pki`（Unix 0700），**不写入插件安装目录，也不再使用共享临时目录**；没有可用的私有目录时直接拒绝启动，而不是把私钥放到别人可读的位置。
- **设备凭据**。密码只在侧车内存中，不落盘、不进工具参数；`devices.json` 仅含主机/端口/用户名等非敏感字段（Unix 0600）。
- **网络直连**。连接会直接连到你填写的 `opc.tcp://主机:端口`（默认 4840），无代理 / 中转之外的外部请求。
- **写入按需下发**。点位区/详情面板改值后，只有点击「写入」按钮才会 `opcua/write`（写后有回读校验）；请确认数值无误再点。改值本身不会自动生效，失焦也不会。

## 待替换 / 已知限制

- 插件身份：`id` = `io.github.yuzhi.opcua`，`publisher` = `yuzhi`，仓库位于 `https://github.com/bobocha214/dbx-plugin-opcua`（publisher 与 GitHub 账号的显示名一致）。改动 `id` / `publisher` / `version` 中任何一项都会改变包内容，需重新打包并重新生成候选元数据。
- 许可证：仓库 `LICENSE` 与 `backend/Cargo.toml` 均为 **MIT**，商店条目的 `license` 字段保持一致。
- 仅 `None` 安全策略；写入仅支持标量类型；未实现订阅与方法调用。
- 本插件自行实现 JSON-RPC（未使用官方 `dbx-plugin-sdk`），因为 `async-opcua` 需要常驻 tokio runtime 驱动会话事件循环，而 SDK 的 handler 是同步的。协议行为已按 SDK 源码对齐。

## 排错：`invalid type: map, expected a sequence`

宿主报 `Plugin '<id>' initialization failed: Failed to decode plugin '<id>' result: invalid type: map, expected a sequence`，原因是 `plugin/initialize` 响应的 **`capabilities` 必须是字符串数组**，不能是对象。

宿主侧按 `Vec<String>` 反序列化该字段（官方 Rust SDK 的 `PluginMetadata.capabilities: Vec<String>`，Go SDK 的 `Capabilities []string`，构造方式为 `.with_capability("connections")`）。正确响应：

```json
{
  "protocolVersion": 1,
  "capabilities": ["connections"],
  "plugin": { "id": "io.github.yuzhi.opcua", "version": "0.2.0" }
}
```

同理，`connection/test` 应返回 `{ "success": true, "message": "..." }`，`connection/connect` / `connection/disconnect` 应返回 `{ "success": true }`。

## 排错：连接下拉框里出现其他协议的连接（如 Modbus device）

`getConnections()` 返回的是**所有插件**的脱敏连接，且摘要字段只有 `{ id, providerId, name, label }` —— **没有 `dbType` / `dialect`**。

如果按 `dbType === "opcua"` 过滤，条件永远不成立，代码就会 fallback 到列表第一项，把别的插件的连接（例如 Modbus device）当成当前连接。本插件的处理方式：

1. 用 `providerId` / `pluginId` / `connectionType` / `databaseType` / `dbType` / `dialect` / `type` / `driver` 等候选字段里**是否包含 `opcua`** 来判断；
2. 识别不出 OPC UA 连接时**绝不自动选中任何连接**，只提示「未发现 OPC UA 连接」；
3. 下拉框里非 OPC UA 的连接会加 `⚠ 非 OPC UA ·` 前缀，手动选中时也会再警告一次。

另外，工作台 `context` 里的 `connectionId`（宿主打开本工作台时传入）优先级最高，优先于列表推断。
