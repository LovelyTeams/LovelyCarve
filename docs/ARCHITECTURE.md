# LovelyCarve 架构说明

LovelyCarve 是一个 Tauri v2 桌面取证工具，另有共用同一后端、不链接 Tauri 的独立 CLI。前端使用 Vue 3、TypeScript、Vite 和 Composition API；后端使用 Rust、异步任务和纯 Rust 的镜像、文件系统与加密容器读取器，命令函数在 `desktop` 特性下注册为 Tauri command。

主流程是：创建或打开案件，添加镜像文件、文件夹证据、物理磁盘或 RAID 成员盘，检测分区和文件系统，浏览文件列表与原类型预览，执行哈希、导出与解锁，为各卷建立索引，再运行全局搜索、时间线、文件恢复和插件分析。

原镜像缺失时，`image_load` 可恢复当前案件已发布的文件系统索引：校验索引格式、检材与卷身份、构建时间和指纹后，沿用案件检材 ID 建立 `index_only` 会话。目录分页、过滤与元数据查询仍由只读的卷索引提供；原镜像的分区几何未知，且所有字节读取都明确失败，不触发自动建索引、哈希或平台识别。文件预览默认显示索引属性，独立窗口同步这一状态。恢复原路径的镜像后重新打开检材，会替换离线会话并恢复正常读取；没有有效当前索引时仍报告打开失败。

离线会话的分析来源定位通过已验证的当前卷索引解析卷入口、祖先链与卷内路径；LVM 逻辑卷可位于分区索引的子树中，无需原盘分区几何。解析保留符号链接跳转限制与删除项唯一性要求，目录未被索引时提示恢复原镜像，定位成功后仍只提供索引属性。

使用与构建入口见 [文档导航](README.md) 和 [开发指南](DEVELOPMENT.md)。本文先按代码结构、证据读取、任务与插件、案件存储与索引、分析功能组织后端实现，再记录主窗口的界面与交互约定；各格式的实现范围与读取器维护要求见 [格式与读取器](formats/README.md)。

主要章节：[前端结构](#前端结构)、[后端结构](#后端结构)、[镜像与证据源](#镜像与证据源)、[任务与事件](#任务与事件)、[插件任务调度](#插件任务调度)、[插件运行时](#插件运行时)、[案件数据库](#案件数据库)、[卷索引](#卷索引)、[时间线](#时间线)、[文件恢复与雕刻](#文件恢复与雕刻)、[界面与交互](#界面与交互)、[功能与 IPC 对照](#功能与-ipc-对照)、[扩展流程](#扩展流程)。

```text
┌────────────────────────────────────────────────────────────┐
│                    Tauri v2 Desktop App                     │
│                                                            │
│  Vue 3 + TypeScript + Vite        Rust backend              │
│  src/App.vue                      src-tauri/src/lib.rs      │
│  src/AppShell.vue          IPC    commands::*               │
│  components/composables ────────► core::*                   │
│  src/lib/ipc/*             events state / tasks / cases     │
│                                                            │
│  WebView2 / WKWebView / WebKitGTK                           │
│                                                            │
│  evidence: images, folders, archives, disks, RAID members   │
└────────────────────────────────────────────────────────────┘
```

## 前端结构

前端采用应用装配、按功能归属的业务模块、共享 UI/能力和类型化 IPC。当前公开接口与资源生命周期见 [前端模块与生命周期](FRONTEND_STRUCTURE.md)。

```text
src/
├── main.ts                 Vue 入口
├── App.vue                 主窗口根组件：主壳 + Toast/确认框宿主
├── AppShell.vue            唯一主壳装配点：标题栏、侧栏、标签页及面板连接
├── app/                    bootstrap、主壳组件、workspace 与跨功能 workflows
├── features/               cases/evidence/files/preview/search/carving/timeline/analysis/tasks/raid/settings
│   └── <功能>/             components、composables、model 与就近测试；按需提供 api.ts
├── components/             ui/feedback/layout/display 共享组件
├── composables/            通用通知、确认、主题、动效与持久化；不引用业务状态
├── views/                  独立 WebView 窗口（文件预览弹窗）
├── lib/ipc/                唯一 Tauri IPC 边界
├── lib/models/             文件定位等跨功能纯契约
├── utils/                  格式化、安全 HTML、CSV 等共享纯函数
├── i18n/                   中英文词典与纯翻译函数；语言偏好由 composables/useLocale.ts 持有
├── styles/themes.css       light/dark 两套主题 token
├── styles/ui.css           全局共享 UI 基元：按钮、输入框、分段/标签切换、徽章、卡片、弹窗壳、菜单、空态、面板标题
└── styles/motion.css       动效层：共享关键帧、基元入场、ui-stagger 依次入场、主题圆形展开
```

重要约定：

- 组件和 composable 不直接 import `@tauri-apps/api/core` 或 `@tauri-apps/api/event`。
- 命令调用走 `src/lib/ipc/client.ts` 的 `invokeCmd`，事件走 `src/lib/ipc/events.ts` 的 `onEvent` / `emitEvent`。
- 新增前后端交互时，同步更新 Rust command、`src-tauri/src/lib.rs` 注册、`src/lib/ipc/*` 类型封装和调用方。
- UI 文案中文优先；样式使用 `src/styles/themes.css` 的 token。控件统一用 `src/styles/ui.css` 的 `ui-*` 基元（`ui-btn`、`ui-input`、`ui-badge`、`ui-modal-*` 等），组件 scoped 样式只写布局和组件特有的视觉；基元均为单类选择器、状态与修饰写在 `:where()` 中，scoped 规则可直接覆盖。结构化文件视图（PE / ELF / Mach-O / ar / GGUF）共用 `report-viewer.css`，SQLite / Realm 数据库视图共用 `db-browser.css`，均通过 `<style scoped src>` 引用。
- 前端规范（设计原则、token 与对比度、字号与间距、基元目录、交互状态与反馈、表格、弹窗与层级、图标、动效、文案、可访问性与自查清单）见 [FRONTEND.md](FRONTEND.md)。
- 原生数据表格统一添加 `data-table` 类，并通过 `<style scoped src="../../../styles/data-table.css">` 引用文件列表基准样式（路径按实际层级调整；12px 字号、36px 常规行、吸顶表头、统一悬停/选中态）。行内 `ui-btn link` 操作（定位、恢复、详情）平时为次要色，悬停、选中或聚焦该行时才显示主题色。列宽、排序和取证状态留在各组件；数据库字段类型和键值字节预览允许按内容增高。分析结果的阅读布局由插件结构声明：`properties` 使用纵向属性列表，其余默认表格；用户可按记录类型切换并保存偏好。表格只显示插件可见字段，无字段时才补名称列；序号 56px、名称回退 240px、来源 220px，字段列宽只由字段类型决定（`columnWidth`：布尔 88px，整数、浮点与时长 112px，大小 120px，枚举 140px，IP 152px，时间戳与哈希 240px，路径 280px），文本、列表与 JSON 平分剩余宽度且每列不少于 200px；总宽超出时横向滚动，不随记录长度或详情开合挤压列宽。属性视图保留同名多条记录与完整值，详情始终包含全部字段与来源。文件列表、搜索与时间线的虚拟列表行高需与公共样式同步，操作按钮限制在 24px，占位行不加边框和内边距。
- 文件列表面板的内部 id 是 `files`。
- 「rich」原类型视图（`features/preview/components/viewers/RichPreviewViewer.vue`）用 `@file-viewer/vue3-full`（Flyfish File
  Viewer，当前 3.1.2），按 `name` prop 的扩展名懒加载渲染器；worker / WASM / 字体等重资产由
  `@file-viewer/vite-plugin`（`vite.config.ts` 中 `copyAssets: { mode: 'build' }, inject: false`）
  复制到 `dist/file-viewer/`（随 frontendDist 进 Tauri 包）。开发环境通过
  `scripts/copy-file-viewer-assets.ts` 按包版本同步到 `public/file-viewer/`，运行时相对
  `{base}/file-viewer/` 取用，不依赖外网。升级使用 `just update-file-viewer <version>`，
  同步固定 Vue 组件和 Vite 插件版本、更新锁文件并刷新开发资源；升级后运行
  `just typecheck`、`just test-fe` 和 `just build-fe`。

IPC 边界由脚本检查：

```bash
just ipc-check
```

等价要求：`rg "@tauri-apps/api/core|@tauri-apps/api/event" src --glob "!src/lib/ipc/**"` 必须为空。

命令经 Tauri 的 `ipc` 协议发送，媒体与大文件预览经 `asset` 协议读取：Windows 上分别是 `http://ipc.localhost`、`http://asset.localhost`（窗口未开启 `useHttpsScheme`，页面源为 `http://tauri.localhost`），macOS / Linux 上是 `ipc://localhost`、`asset://localhost`。`tauri.conf.json` 的 CSP 必须在 `connect-src` 与 `media-src` 中放行它们，否则命令全部退回较慢的 postMessage 通道（二进制结果按 JSON 数组传输），音视频和大文件预览也无法加载。`tauri dev` 直接加载开发服务器、不应用 CSP，只有打包后的程序会暴露这类问题，所以由 `host.rs` 的 `csp_admits_the_ipc_and_asset_protocols` 测试检查。

应用层 `bindWorkspaceServices.ts` 持有案件、任务、分析、证据的注册回调和生产 disposer。任务/分析通过可替换的只读上下文订阅当前案件，避免直接引用案件单例造成循环。案件切换先关闭标签和视图，再等待标签防抖及已发出的派生数据写入，然后调用后端；请求代际防止旧读取、水合、选择器或订阅回填。迟到句柄即时释放，dispose 幂等；切页保留后台任务，不等于取消或卸载证据。

功能内部就近引用实现；功能之间只使用声明的 `api.ts`、组件入口或纯契约。共享层不引用业务，纯模型无响应式/宿主 I/O。`just frontend-structure-check` 使用 TS AST 和 Vue SFC 解析器检查两类 script、静态/动态/type-only import、别名、失效 import/style 路径、允许的跨功能边及运行时依赖环。允许边与所有权表见 [前端模块与生命周期](FRONTEND_STRUCTURE.md)，具体规则在 `scripts/lib/frontend-structure.ts`。

主窗口与独立预览保持两个动态根；`app/workspace/panels.ts` 的七个面板仍懒加载，加载提示延迟 120ms。五类 KeepAlive 面板保持原 id 和证据复用规则；标签的五份 fileSession LRU 不是全部面板的状态快照。重格式 viewer 继续在详情内懒加载，公开状态 API 不导出 viewer。

## 后端结构

`src-tauri/` 保留单个应用 Cargo crate，按入口、应用工作流、命令、共享状态与核心域组织。基础证据读者不引用文件系统或插件实现，文件系统不引用 catalog 或插件宿主，持久化调度器不直接读写分析结果和时间线。案件发布、索引和路径模型仍按业务协作；十二个域不要求形成完全独立的 crate 或 DAG。

```text
src-tauri/src/
├── lib.rs                  唯一的命令注册表（invoke_handler!）；desktop 特性下的 Tauri builder
├── main.rs                 桌面入口（desktop 特性）
├── bin/                    lovelycarve-cli 入口
├── host.rs + host/         与 Tauri 无关的宿主接口（State、AppHandle、LeaseOwner、Response）及 desktop 适配
├── cli/                    独立 CLI：命令树、地址与别名、执行、输出、shell、batch、案件后台进程与生成的 rpc 分发
├── app.rs + app/           setup、lifecycle、access、error、module_catalog
│   └── workflows/          证据加载/卸载、案件、快照、识别、Docker、挂载、外部卷和插件任务编排
├── state.rs + state/       AppState；预览、快照、遍历与运行状态辅助类型
├── task_manager.rs + task_manager/  即时任务登记、取消、资源、模型和测试
├── commands.rs + commands/ 命令层，按十个业务域组织；desktop 特性下注册为 Tauri command
└── core/mod.rs             只声明十二个职责域
    ├── evidence.rs + evidence/     镜像、读者、加密、分区、RAID、物理盘
    ├── filesystem.rs + filesystem/ 卷适配、文件树、读写投影、Docker
    ├── catalog.rs + catalog/       卷索引、目录查询、卷遍历和容器索引
    ├── casework.rs + casework/     案件台账、审计、锁和检材存储
    ├── analysis.rs + analysis/     识别、结果查询和 BCP
    ├── carving.rs + carving/       雕刻引擎、扫描、格式和会话
    ├── search.rs + search/         全局搜索、关键词/正则和搜索存储
    ├── timeline.rs + timeline/     时间线投影、存储、USN 和 mactime
    ├── preview.rs + preview/       二进制、SQLite、表格和其他原类型预览
    ├── extensions.rs + extensions/ 插件宿主和持久化任务调度
    ├── platform.rs + platform/     原生组件加载、FFI、Dokan、Windows 共享、资源和进程 CPU 时间
    └── common.rs + common/         哈希、自然排序和文本解码
```

`commands` 的十个域是 `evidence`、`casework`、`filesystem`、`preview`、`analysis`、`carving`、`search`、`timeline`、`extensions`、`system`。跨域流程在 `app/workflows` 中复用；应用层不调用命令层，`core` 不依赖 app、commands、state、cli 或 Tauri。应用错误定义在 `app/error.rs`（见[错误与错误码](#错误与错误码)），`commands/app_error.rs` 保留传输层导出。

`lib.rs` 保留唯一的命令注册表，以及 `desktop` 特性下的 Tauri builder。`app/setup.rs` 的 `initialize`（插件发现、任务调度、媒体缓存）由桌面 `setup` 和 CLI 共用，桌面退出和 CLI 共用 `app/lifecycle.rs` 的媒体、插件清理步骤。CLI 的构建脚本沿模块声明解析嵌套命令路径和真实函数签名，生成 `rpc` 的分发代码与参数清单（见[命令行与桌面只读挂载](#命令行与桌面只读挂载)）。

`python/` 是 PyO3 / maturin 的只读 `lovelycarve` 包，直接使用 `DiskImage`、`EvidenceSession` 与文件系统读取接口，不经过命令、`AppState` 或应用初始化。它启用后端 `reader-library` 库配置，排除应用、案件、catalog、分析、预览、搜索、插件和挂载模块；默认 CLI、`desktop` 及后端单元测试仍编译完整模块。Cargo 依赖图暂与后端共用，扩展只链接读取实现。证据路径规范化实现在 `common::evidence_path`，原有 `casework::case::evidence_path_key` 保留同一函数的重导出，使读取器不必依赖案件模块。

Python 的 `Path` 与 CLI 地址用同一套路径解析：`core::filesystem::tree::path_resolution` 的 `PathResolution` 是不自己列目录的状态机，调用方列出它要的目录、把条目交给 `Lookup` 再交回，名称匹配、`case_rule`（哪些卷忽略大小写）与卷内符号链接的跟随都在这里；CLI 用异步的索引分页驱动它，Python 绑定在读取线程上用实时列表驱动它。`FsSession` 的卷句柄不能跨线程移动（ext4 读取器内部用 `Rc`），所以每份 Python 镜像有一组读取线程（`python/src/readers.rs`），每个线程持有一个 `FsSession`，调用交给空闲线程，已打开的卷在调用之间保留；`FsSession::read_range_direct` 返回 `None` 的文件（如压缩归档成员）由各自的流线程（`python/src/stream.rs`）用 `stream_file_range` 顺序读出，经短队列交给读取方。严格的读故障策略用 `DiskImage::read_faults_collected` 在交出每块之前检查。Python API、构建与限制见 [Python 读取库](../python/README.md)。

### 错误与错误码

后端只有一套错误码：`core::common::error::ErrorCode`，IPC、CLI 和 Python 绑定共用，线上名称为 `cancelled`、`notFound`、`invalidInput`、`unsupportedFormat`、`corruptData`、`resourceLimit`、`sourceChanged`、`permissionDenied`、`ffiUnavailable`、`taskPanicked`、`caseLocked`、`io`、`internal`。错误类型一律用 `thiserror` 派生，不手写 `Display` / `Error`，也不把 `String` 当作错误类型。

- 引擎内部用 `anyhow` 传播错误，用 `.context(...)` 记录每一步。调用方要据以分支的失败以 `Failure` 抛出（`Failure::not_found(...)`、`Failure::cancelled(...)`、`Failure::corrupt(...)` 等）：既可以是根错误（`bail!` / `ensure!` / `anyhow!`），也可以作为上下文附在下层错误上。`Failure` 的显示文本就是它的消息，抛出它不改变任何用户可见文字。没有声明种类的失败为 `internal`。
- 失败集合封闭、调用方要逐项处理的领域定义自己的 thiserror 枚举（如 `SchedError`、`PluginError`、`CarveScanError`、`RecordWriteError`、`CaseLocked`），由 `app/error.rs` 以穷举 `match` 映射到错误码。
- `AppError` 是命令的 IPC 错误形状。`From<anyhow::Error>` 按错误链中的类型确定错误码：链中任一处的取消优先，其次取最外层带类型的原因（`Failure`、按 `io::ErrorKind` 分类的主机 I/O 错误、`CaseLocked`、`MissingDataStream`、`PluginError`、`JoinError`）。错误码不由消息文本推断；消息保留 `{error:#}` 的完整上下文链。`retryable` 由错误码决定（`sourceChanged`、`io`）。
- CLI 的 `CliError` 使用同一套错误码：后端命令的错误原样转发，CLI 直接调用引擎时按同一规则分类；此外有自己的 `usage`、`noImage`、`aborted`、`tasksFailed`、`sessionExited` 等。Python 绑定把 `notFound` / `permissionDenied` 抛为 `FileNotFoundError` / `PermissionError`，其余读取失败为 `OSError`。
- 插件任务落库的失败说明和 RAID 元数据探测的诊断原因是记录下来的文本，不是错误类型。

### 原生组件

体积大、接口窄且只在部分操作中用到的依赖放在原生组件里，主程序和 CLI 不链接它们。`src-tauri/components/` 是独立的 Cargo 工作区：`abi`（`lovelycarve-component-abi`）定义 C ABI v1 和各组件的方法契约，宿主与组件共用；`inference` 构建推理组件 `lovelycarve_inference.dll`（Linux / macOS 为 `liblovelycarve_inference.so` / `.dylib`），内含静态链接的 ONNX Runtime、内嵌的 Magika 模型和可选的 PP-OCRv6 管线。内容类型识别（`fs_identify_type`，CLI 的 `identify`）和 OCR（`ocr_scan`）通过它运行，可执行文件因此不再链接 ONNX Runtime，启动时也不加载它依赖的 DirectML、D3D12 与 C++ 运行库。

`core::platform::components` 在第一次调用时加载组件，此后在进程内一直保留，不卸载。它只搜索可执行文件所在目录；Cargo 的测试与示例程序（位于 `deps/`、`examples/`，或较新构建目录布局下的 `build/<包>/<哈希>/out/`）另加上所在的 profile 目录。当前目录和 `PATH` 不在搜索范围内，检材目录无法植入同名库；组件自身的依赖从组件目录和系统目录解析。入口 `lovelycarve_component_v1` 返回函数表，宿主校验 ABI 版本和表大小。每次调用传入方法名、JSON 参数和二进制载荷（文件字节不重新编码），应答缓冲由组件分配、并由组件的 `free_buffer` 释放；panic 在边界被捕获并转为错误应答。加载失败不缓存，补上组件后下一次调用即可加载。

组件构建在宿主的 target 目录中（`components/.cargo/config.toml`；设置 `CARGO_TARGET_DIR` 时两边一同改变），与开发版、测试和 release 可执行文件相邻，`dev`、`test-cli`、`build-cli` 和 `build-release` 等配方会先运行 `build-components`。安装包、便携包和 CLI 包从 `src-tauri/tauri.components.conf.json` 获取同一组库，放在主程序旁。OCR 由组件的 `ocr` / `ocr-cuda` 特性决定；带 OCR 的构建由 ort-sys 构建脚本把 ONNX Runtime 的执行提供者与 DirectML DLL 链接到同一个 profile 目录，ONNX Runtime 在组件旁加载它们（`src-tauri/vendor/ort-sys` 修正了它在 Cargo 新构建目录布局下的路径推算）。组件的 `component.describe` 报告 `fileTypes` 和 OCR 执行方式（`cpu` / `cuda` / 无）；CLI `system` 的 `ocr`、`ocrCuda` 和 `components.inference` 都取自实际加载的组件。`ocr_scan` 登记任务前先加载组件，CUDA 构建的 OCR 任务占用 GPU 槽位，其余占用 CPU 槽位。新增组件时，方法与载荷写进 `abi` 的契约模块，宿主只依赖 `abi`，不把组件的依赖加回主 crate。

命令函数不直接依赖 Tauri：状态、应用句柄、二进制响应和媒体租约所有者分别使用 `host::State`、`host::AppHandle`、`host::Response` 和 `host::LeaseOwner`，函数以 `#[cfg_attr(feature = "desktop", tauri::command)]` 标注。`desktop` 特性（`tauri.conf.json` 的 `build.features` 为 `tauri dev/build` 开启）引入 tauri、对话框与文件插件和 tauri-build，并由 `host/tauri_adapter.rs` 为这些类型实现 `CommandArg` / `IpcResponse`：状态取自 Tauri 托管状态，`AppHandle` 把事件转给 Tauri `emit` 并提供应用数据目录，`LeaseOwner` 对应调用窗口（窗口关闭即租约结束），`Response` 以原始字节返回。CLI 构建不启用该特性，`AppHandle` 的事件交给 CLI 的进度显示、`--events` 的标准错误和后台任务跟踪，`LeaseOwner` 归进程所有。两种构建使用同一个应用数据目录，目录名取自 `tauri.conf.json` 的 identifier（构建脚本导出为 `LOVELYCARVE_APP_IDENTIFIER`）；CLI 可由环境变量 `LOVELYCARVE_DATA_DIR` 换到另一个目录，桌面端不读取它。命令需要新的宿主能力时扩展 `host` 类型，不在命令中引用 Tauri 类型。

命令参数里的检材、文件节点和卷标识使用 `core::common::ids` 的 `ImageId`、`NodeId`、`VolumeKey`。它们序列化为普通字符串，IPC 与 CLI `rpc` 的写法不变；`DiskImage::id`、`AppState.images` 的键和任务登记的检材同样是 `ImageId`。按卷、按节点的表用组合键 `VolumeRef` / `NodeRef`，不用字符串元组或拼接字符串。ID 可解引用为 `&str`，仍接收 `&str` 的读取与存储函数可以直接使用；从字符串得到 ID 必须显式转换，所以类型化参数不会误收另一种 ID。前端的对应类型在 `src/lib/ipc/ids.ts`。

`filedb_volumes` 的 `indexes` 列出当前已发布索引对各文件系统的覆盖：直接卷索引的 `pathPrefix` 为 null，父分区内逻辑卷的覆盖由索引中的实际节点路径定位。`filedb_query_files` 区分缺失索引与零命中，并在查询前验证索引身份和完整性；截断索引不能产生完整的否定结论。

CLI 的批量调度位于 `cli/batch.rs`。`batch --jobs N` 使用有界输入队列和阻塞工作线程，主协调器统一发布按请求 ID 关联的 JSON 响应；stdin 等待不会阻塞完成结果输出。只读查询可以重叠执行，其余命令先等待已有请求完成；案件后台进程以读写门实现同样的规则。结构化 `$ref` 等待先前请求结果，EOF 收齐请求后再等待后台任务。新增命令默认是屏障；确认其生命周期与并发安全后，才在 `cli/cmd.rs` 的 `meta_of` 中列为查询，`schema` 的 `concurrent` 字段随之公开。

`src-tauri/examples/` 按用途分类，所有 example 目标在 Cargo 中显式声明，通过 `just run-example <名称>` 调用；`just check-examples` 检查这些目标，用法见 [后端探针](../src-tauri/examples/README.md)。新增模块使用 `<name>.rs` 加 `<name>/`，不新增 `mod.rs`。

`core::evidence::image::DiskImage` 负责镜像源、分区布局、字节读取、解密和定位缓存。`AppState.images` 登记的对象是 `Arc<core::filesystem::evidence_session::EvidenceSession>`：它持有同一个字节读者，并拥有宿主 Docker、NTFS 删除记录投影、ext 卷的布局（超级块、组描述符与日志回放结果）与 jbd2 日志历史（每卷扫描一次，日志中的删除项与 `fs_ext4_journal*` 共用）及外部卷注册表。字节扫描、RAID、哈希和源字节导出借用 `disk_image()`；文件树、预览和插件证据浏览借用 session。原证据 ID、路径、序列化字段和分区寻址保持不变。

BCP 导入由内置任务流式读取 ZIP 成员或目录分片，按索引字段生成记录结构并经 `record_store` 分批写入检材的 `records.db`。所有分片完成后才发布，失败或取消时丢弃暂存运行。原始字段值、来源分片与分片内字节位置随记录保存；与插件结果共用结果树、分页、检索和审计查询。

BCP 的应用与账号分组从已发布记录读取，提供各组的总数和已删除数。桌面端用应用编码映射构建目录；结果查询沿用已发布的运行和记录类型，以原始应用编码及账号限定范围。

`EvidenceSession::raw_export_reader` 提供独立的 RAW 导出投影。`image_export_raw` 默认 `mode: source`，桌面镜像头部使用 `unlockedPartitions`，导出开始时固定各已解锁分区（BitLocker / LUKS / VeraCrypt / FileVault）的明文视图。明文放在原分区起始位置，容器开销对应的分区尾部补零；整盘大小、分区表、未解锁分区和分区间隙保留原字节。范围重叠、溢出、越界、明文过长及短读明确失败，关闭解密会话不回退到密文。该投影不影响普通读取、源哈希和证据身份；尾部补零是导出转换规则，源坏区仍沿用读故障审计。导出目标以 `create_new` 创建。

Buffalo ENC / Broadcom TRX、TP-Link SafeLoader、U-Boot legacy uImage 与 Netgear CHK 固件由 `evidence/readers/firmware.rs` 在打开阶段校验封装并定位分段，Buffalo ENC 另建立明文视图；原始字节读取与源哈希保留容器内容。固件段按字节寻址，SquashFS 适配器通过 backhand 的版本无关接口选择 v1/v2、标准 v3/v4 或 DD-WRT `hsqt` 逐块参数 LZMA 读者，标准 v3 块优先 gzip、其次用纯 Rust adaptive / 标准 LZMA 解码并验证终止与源边界；范围、流式与完整读取共用同一逻辑内容。v1/v2 在读取器 crate 内建立有界元数据与块计划，旧特殊文件时间不代入文件系统创建时间，无 EOS 的已知长度 LZMA 由独立 Rust 解码器验证最终 range code 和源 EOF。范围与上游依据见 [固件](formats/FIRMWARE.md) 和 [SquashFS](formats/SQUASHFS.md)。

Sercomm NAND ZIP 固件由独立 Rust `sercomm-firmware` 库复用 ZIP / DEFLATE / UBI 读取能力，验证 seal、成员范围、CRC、尾部与 NAND 布局，宿主复用 uImage CRC 校验。`FirmwareImage` 只持有逻辑 `SectorSource` 与元数据，`DiskImage` 之间不相互持有；源 `DiskImage` 保留压缩字节与真实分段范围，由 `EvidenceSession` 构建并持有独立的 native firmware views；文件系统分派只对对应的分段 / UBI 节点解析逻辑字节，普通源读取及 RAW 导出不走该视图。视图沿用检材与分段 ID，快照取逻辑卷长，压缩数据不生成伪造物理 runs；不占用加密解锁槽，也不进入 `unlockedPartitions`。native view 与活动读取句柄由会话所有，释放后不保留额外全局缓存。

MINIFS 适配器 `filesystem::volumes::minifs` 复用本仓库独立 Rust `minifs` 库，通过有界 `ReadAt` 读取 v3 名称、文件与共享 LZMA 块索引；目录由路径合成，完整、流式和范围读取共用一个可释放的解压块缓存。裸镜像和 TP-Link 显式分段保留字节几何、源身份和原始容器字节，不虚构时间戳或物理 runs。旧布局与外层完整性边界见 [MINIFS](formats/MINIFS.md)。

JFFS2 适配器 `filesystem::volumes::jffs2` 通过有界 `ReadAt` 复用改造后的 vendor `jffs2::Jffs2Image`。扫描校验节点结构，建立最高版本目录 / inode 和非重叠片段索引；文件数据延迟校验与解码。`jffs2:part:` 节点按分区和路径区分硬链接身份，完整、流式与范围读取共用索引，源字节不变。支持边界见 [JFFS2](formats/JFFS2.md)。

YAFFS2 适配器 `filesystem::volumes::yaffs2` 通过有界 `ReadAt` 和 `Box<dyn ReadOnlyFilesystem>` 复用 Rust `yaffs2-reader`，具体页索引及其所有权留在库内。根据 page / spare 标签探测几何，按 sequence 与物理页序重建当前名称、shrink / shadow 与数据页；`yaffs2:part:` 路径保留硬链接目录身份，内容 inode 沿用目标。完整、流式与范围读取共用逻辑页图；原始读取保留 OOB，不生成虚假的连续物理 runs。支持范围与 NAND ECC 限制见 [YAFFS2](formats/YAFFS2.md)。

同一 Rust 库的 YAFFS1 扩展使用独立分散 tags / ECC 与前向 serial 扫描，复用只读接口和目录索引。分区类型与节点前缀为 `yaffs1`，适配器检查前缀与实际布局一致，不能通过另一版本前缀访问或混用缓存。已分配数据读取验证完整 512 字节页的已提供 ECC；宿主采用头声明长度，库可按已知源配置选择数据页长度策略。范围见 [YAFFS1](formats/YAFFS1.md)。

UBIFS 适配器 `filesystem::volumes::ubifs` 将裸分区、固件明文和 UBI 逻辑卷接到 vendor `ubidump::UbifsImage` 的有界 `ReadAt`。按主节点选择已提交索引，缓存目录/inode 和数据键位置；数据 CRC 与解码延迟到实际范围读取。`ubifs:part:` 与 `ubifs:ubi:part:` 节点保留分区、卷与路径身份，硬链接不折叠成同一个目录节点；源读始终保留原始证据。支持边界见 [UBIFS](formats/UBIFS.md)。

CramFS / Linux ROMFS 复用 vendor 的 lamfold Rust 读取器，适配器位于 `filesystem/volumes/rom_images.rs`。完整、流式与范围读取经同一文件内容路径，声明范围、CRC/校验和与循环目录明确校验；裸镜像用字节几何，真实分区保留原始 LBA，原容器字节不变。能力和限制见 [ROM_IMAGES](formats/ROM_IMAGES.md)。

卸载（`remove_image_runtime`）先撤销 AppState 登记并递归卸载派生镜像，再取消该镜像的任务并等它们停下（`TaskManager::wait_image_stopped`，最多 5 秒，超时只记警告），之后才停止挂载、移除其他缓存。字节读者本身不持有插件连接。`remove_image_runtime` 解构 `AppState` 的全部字段：新增字段不写明卸载时如何清理（或为何不涉及检材）就无法编译。

`core/extensions/task_scheduler` 保留台账、状态机、派发、恢复、进度、看门狗和 post-action 契约。生产 `PluginTaskRunner` 位于 `app/workflows/scheduler.rs`，负责准备运行（`core/extensions/plugin/run_setup.rs`）、实例存活、执行、`records.db` 发布、时间线投影和结果清理；清理失败仍按原语义记录告警并完成任务删除。插件 SDK 保留 ABI、包描述、LPP 载荷与记录结构定义，`core/analysis/results/` 的 `record_store` / `record_query` 按结构保存与查询类型化记录，`result_read` 是桌面结果树与 CLI `results` 共用的读取契约（按记录类型合并已发布的运行，键集游标固定所读的运行），`models.rs` 是结果树、表格与详情的 IPC 投影；存储不依赖插件宿主，插件卸载后结果仍可读，读取已发布的结果也不需要案件锁或检材。

LVM 标签/CRC/活动副本位于 `evidence/partitions/lvm2/header.rs`，有界文本 grammar 与 VG/PV/LV/segment/stripe 模型位于 `text.rs`，完整线性 LV 字节映射与 read/seek 位于 `layout.rs`；文件系统与 RAID 共用。活动 ring 回绕、远端备份和成员 UUID 按同一读取规则处理，不以历史文本扫描替代损坏的当前副本。原生 ext/XFS/Btrfs/NTFS 读者支持单 PV 碎片段，来源 runs 映射回原始镜像；完整线性 LV 由 RAID 检测消费：作为 md 成员，或注册为可选择的合成检材（单 PV 与跨 PV 一致），缺失成员不缩短为可读卷。文件系统层构造导航、原始 LV 文件与未使用 PE 投影，RAID 不反向调用导航实现。完整 libvslvm API 对照与限制见 [LVM2](formats/LVM.md)。

RAID 检测（`evidence/raid`）分七步：读取各检材的 LVM PV 并物化完整线性 LV；在 LV、分区和整盘上探测 md 超级块（0.90 / 1.0 / 1.1 / 1.2，末尾超级块归属最内层设备）；`md_array.rs` 以事件计数最高的超级块为准判定当前成员、槽位与降级条件，`source/build.rs` 按级别构建 linear、RAID0/1/4/5/6/10 读取器；不属于整盘 md 成员的整盘检材再探测 Intel IMSM（`imsm.rs`）与 SNIA DDF（`ddf.rs`）容器元数据，`imsm_identity.rs` 把检材对应到 IMSM 磁盘记录，`imsm_array.rs` / `ddf_array.rs` 选定权威副本并把成员对应到槽位，`firmware.rs` 按同一套降级规则用同一个 `build_volume` 组装每个卷；阵列上的 PV 与检材上的 PV 重新组成卷组（固件 RAID 成员盘上看到的 PV 不计入），跨 PV 的 LV 另行组装；按文件系统 UUID 归组 Btrfs 成员，验证完整性后登记合成检材；剩余等大镜像交给无元数据启发式，前面已识别的成员不参与。读取器只读数据块，缺失列按 P / Q 或副本重建，阵列范围内的短读报错。元数据仍登记但未加载的成员不触发自动降级，前端通过 `raid_auto_detect` 的 `degradedSets` 传入检验人员的确认。格式能力与限制见 [Linux md RAID](formats/MDRAID.md) 与 [固件 RAID](formats/FIRMWARE_RAID.md)。

无元数据 RAID 按等大小分组后，每块成员的奇偶采样行、占用采样和数据偏移探测每组只读取一次：各成员并行读取，同一成员按偏移升序读取以复用其 64 KiB 块缓存；子集排序、奇偶投票、陈旧成员判定和偏移推导都在内存中计算，不再为每项检查和每个候选子集重读、重解压成员。数据偏移探测保留小偏移候选，并以 512 KiB 步长扫描各成员前 256 MiB；只有命中 MBR、NTFS 或 ext4 签名的偏移才进入重组搜索，偏移候选总数最多 32 个，随后仍须通过文件系统结构和目录／MFT 验证。ext4 验证最多检查 256 个 inode 和 24 个目录，继续进入共享目录的子树并核对 `.`／`..`，不要求根下存在三个目录；备份超级块及已知文件格式的正文签名优先用于区分早期目录同样可读的布局，文件扩展名与签名不一致只是不贡献分数。此路径覆盖 mdadm 头被清空而数据区仍在大预留区之后的 NAS 检材。`just run-example probe_raid --member-signatures <image>...` 可只读检查成员头尾和该范围内的 ext4 签名；真实 NAS 回归可设置 `LOVELYCARVE_NAS_FIXTURE_DIR` 后运行 `just test real_nas_erased_mdadm -- --ignored`。

读者入口保留公共模型、打开方式和源身份；具体实现按职责放在入口同名目录。Btrfs 分为 open/devices/chunks/directory/data/tree/codec，NTFS 分为 backing/records/directory/deleted/scan/read/layout/metadata/models/filetime 与 logical_stream/data_stream/lznt1/wof/reparse/forensic_metadata/security/mft_metadata/recovery，ZFS 分为 directory/read；`fs_dispatch` 保留 Volume/FsAdapter 契约和原注册顺序，各特殊卷适配在 ntfs/ext4/btrfs/zfs 子模块。RAID 的 manual/detect/members/progress/mdadm_super/md_array/firmware/imsm/imsm_identity/imsm_array/ddf/ddf_geometry/ddf_array/lvm_meta/lvm_stack/probe/xfs_probe、读取器 source/（striped/mirror/raid10/linear/parity_layout/gf256/rebuild/traced/build）与 heuristic 的 samples/search/parity/validation/ext4_probe/ext4_anchor/ntfs_probe/output 分开，原探测优先级、搜索预算和取消检查不变。

插件 client 保留请求句柄和实例存活状态，process/connection/router/host_requests 分别负责启动、握手、消息路由和反向 RPC；`run_context` 服务一次运行的 `run.*` / `file.*` / `view.*` 调用，`view` 实现系统视图与检材视图。Dokan 入口保留挂载会话和引用计数，filesystem/callbacks/paths/read 负责上下文、只读回调、路径和读取缓存。ReFS 通过本地 `refs-reader` crate 解析只读卷，filesystem 的 refs/backing/walk 分别负责节点适配、证据范围读取和可取消遍历；目录缓存随卷释放。普通文件、ADS 与快照版本按同一 extent 映射随机读取；platform/ffi 的旧实现只在显式 `refs-dll-oracle` 验证功能下编译。XLSX 预览分为 workbook/format/style，案件状态将检材登记和卷发布分别放在 case/evidence.rs、case/volumes.rs。相关原有测试与实现同域。

`commands.rs` 同时存放各命令文件共享的辅助函数。后端 CSV 导出（时间线、全局搜索）的数据单元格都经
`commands::quote_csv_field` 转义：以 `=`、`+`、`-`、`@`、制表符或回车开头的值前置 `'`（`-12`、`-3.5` 等纯负数除外），
防止检材取值在电子表格中作为公式执行；前端分析结果导出的 `utils/exportFormat.ts` `csvEscape` 使用同一规则。
新增 CSV 导出须复用二者之一。

`src-tauri/src/lib.rs` 是后端命令注册的唯一入口。当前已注册的主要命令域包括：

- 镜像：`image_load`、`image_nested_path`、`image_info`、`image_bad_regions`、`image_unload`、`image_list`、`image_export_raw`、`image_hash_compute`
- RAID/物理磁盘：`raid_auto_detect`、`raid_manual_assemble`、`physical_disks_list`
- 文件恢复（文件系统记录与签名雕刻）：`carve_formats`、`carve_start`、`carve_scan_status`、`carve_scan_pause`、`carve_scan_resume`、`carve_scan_list`、`carve_scan_remove`、`carve_results_page`、`carve_filesystem_results`、`carve_preview`、`carve_recover`
- 文件系统：`fs_children`、`fs_flat_page`、`fs_flat_ext_counts`、`fs_read`、`fs_read_large`、`fs_media_temp`、`fs_preview*`、`fs_export*`、`fs_digest`、`fs_identify_type`
- Windows 事件日志与注册表：`fs_evtx_preview`（建立或复用索引并返回概况）、`fs_evtx_records`（筛选后的一页记录）、`fs_evtx_event`
  （一条事件的字段与 XML），日志整份读入后由 vendored `evtx` 逐块解析，索引缓存在 `AppState::evtx_session`；`fs_registry_preview`、
  `fs_registry_key`、`fs_registry_value`、`fs_registry_search`（分步搜索，每步之间释放配置单元，新的搜索打断旧的），配置单元与同目录的
  `.LOG1` / `.LOG2` 由 vendored notatin 打开并缓存在 `AppState::registry_session`；属性列表为 `fs_plist_preview`。两个会话槽都在卸载检材时清除。
- 原类型预览：SQLite、Realm、二进制、GGUF、ZIP、CSV、Vim swap 等（后端解析）；KeePass KDBX 由 `fs_kdbx_header`（无需密钥的外部头部）、
  `fs_kdbx_open`（凭据为密码 / 宿主或同检材密钥文件 / 转换密钥，凭据错误为 `invalidInput`）和 `fs_kdbx_attachment`（≤1 MiB 附件字节）读取，
  解析在 vendored `kdbx-reader`，前端解密后只保留转换密钥用于后续读取；文档/办公/邮件/电子书/压缩包/CAD/3D/图表，
  以及 WebView 不能解码的 HEIC、TIFF、JPEG XL 图片等「rich」类别由前端 Flyfish File Viewer 渲染，字节经 `fs_read_large`（≤16 MiB，可取消且受任务并发限制的 ArrayBuffer）或
  `fs_media_temp` + asset 协议供给。PDF 支持 Range，单文件≤4 GiB；非流式富预览≤64 MiB，超限提示导出。
  `previewRequest` 为每个查看器分配 UUID，切换/卸载时取消读取并调用 `fs_media_release` 释放缓存引用，迟到响应同样释放。
  同一 `(image,node,ext)` 的物化互斥，完成前使用唯一临时文件，单写入通道约束瞬时磁盘占用。
  `MediaTempCache` 的 4 GiB / 6 文件预算只淘汰无人引用的最久未使用文件；独立窗口销毁由后端兜底释放引用。
  新缓存位于 `lovelycarve-preview-cache/<uuid>`，持有目录外的进程锁；启动只回收能取得锁的旧目录，退出清理当前目录。
- 卷/挂载：`fs_mount_supported`、`fs_mount_readonly`、`fs_unmount_readonly`、`fs_mounts`、`fs_share_mount` / `fs_unshare_mount`、挂载点建议和创建
- 加密卷：`encrypted_volume_unlock` 统一解锁 BitLocker / LUKS / VeraCrypt / FileVault，`bitlocker_inspect` / `filevault_inspect` 读取无凭据元数据，`bitlocker_scan_memory` 在内存镜像中查找 VMK
- 案件和快照：案件创建/打开/关闭、证据列表/移除、卷快照构建/列表/删除
- 插件与任务调度：`plugin_list`/`plugin_inspect`/`plugin_install`/`plugin_uninstall`/`plugin_readme`；
  插件市场 `plugin_market_list`/`download`/`release`/`index`；
  `sched_task_functions`、`sched_targets_list`、`sched_task_create`、`sched_task_batch_create`、
  `sched_task_cancel`/`start`/`restart`/`remove`、`sched_evidence_post_actions_set`；
  `analysis_result_tree`、`analysis_records_page`、`analysis_record_values`、`analysis_record_detail`、`analysis_run_get`
- 任务中心：`task_list`、`task_status`、`task_cancel`
- 系统辅助：模块摘要、路径信息与在文件管理器中显示、二维码、OCR、OS 检测、Windows 盘符识别
- 全局搜索、时间线、加密卷与 iOS 备份解锁、卷影副本、BCP、标签与派生数据等其余命令见[功能与 IPC 对照](#功能与-ipc-对照)

若前端调用未注册命令，必须按功能清单处理为恢复后端、隐藏入口，或显示明确不可用说明。

## 核心数据流

1. `AppShell.vue` 通过案件管理器确保当前有活动案件。
2. 用户选择镜像文件、文件夹证据、物理磁盘或 RAID 成员。
3. 前端调用 `image_load`，后端把证据注册到内存状态和活动案件。

4. 侧栏显示镜像信息与文件列表。文件树展开目录时调用 `fs_children_page`（后端排除已删除项、目录优先，
   只读取到前 300 个文件所在的页），子项计数只对可见行查询。
5. 文件详情通过 `fs_preview`、原类型预览命令读取内容。文本类视图只经 `fs_preview_text_encoding`
   取 `fs_preview_text` 第一段的编码结论，再用 `TextDecoder` 解码 `fs_preview` 已返回的同一段字节
   （encoding_rs 与 `TextDecoder` 遵循同一份 WHATWG 编码标准；`continues` 为真时末尾截断的字符
   不进文本）；WebView 不支持该编码时才回退到返回整段文本的 `fs_preview_text`。「rich」类别由前端
   `RichPreviewViewer`（Flyfish File Viewer）自取字节（`fs_read_large` / `fs_media_temp`）渲染。
6. 长任务通过 Tauri event 推送进度，例如镜像加载、哈希、导出、BitLocker、快照构建。

## 镜像与证据源

支持的主要源类型：

| 类型 | 后端路径 | 说明 |
| --- | --- | --- |
| RAW / DD / IMG / ISO / CUE | `core::evidence::image` + `vendor/smraw` + `readers::cue` | 单文件 mmap、分段 RAW positioned I/O；CUE 多文件/多轨保持原始字节，轨道用字节跨度寻址；Mode 1 / XA Form 1 单独投影 2048 字节文件系统数据；CUE 与所有成员进入稳定性及指纹，见 [SMRAW](formats/SMRAW.md) 与 [CDFS](formats/CDFS.md) |
| E01 / Ex01 | `core::evidence::readers::ewf_image` → vendored `ewf` (SecurityRonin/ewf-forensic) | 纯 Rust、多分卷、随机读取、v1 延迟块索引；无需 libewf DLL |
| VMDK | `core::evidence::readers::vmdk_image` + `vendor/vmdk` | vmdk-forensic 的纯 Rust flat / sparse / streamOptimized 读取；分卷与父盘源变化检测 |
| QCOW / QCOW2 | vendored `qcow2` | v1/2/3 稀疏/DEFLATE 虚拟盘、RAW/QCOW backing chains；legacy AES 通过 image_load 可选凭据打开，能力与边界见 [QCOW](formats/QCOW.md) |
| VDI | vendored `vdi` | VirtualBox VDI 1.1 动态盘与固定盘，只读稀疏随机访问；差分盘明确拒绝 |
| Parallels PHDI | vendored `phdi` | XML / .hdd bundle、v2 Plain / Sparse / Split / 差分父链；直接逻辑随机读、所有父链文件稳定性与指纹，见 [PHDI](formats/PHDI.md) |
| BitLocker | `core::evidence::crypto::{bitlocker, bde_image}` + `vendor/bitlocker` | 纯 Rust 密码/恢复密码/明文密钥/BEK/VMK/FVEK；六种 AES、Vista、EOW；经共用的 `encrypted_image` 解锁为单卷明文视图，直接读取分区，无 DLL 或临时整卷转储；验证边界见 [BITLOCKER](formats/BITLOCKER.md) |
| VHD / VHDX | `core::evidence::readers::vhd_image` → `vendor/vhd` / `vendor/vhdx` | 纯 Rust 固定/动态盘随机读取。VHDX 支持内存日志重放与校验过的相对路径父链，见 [VHD / VHDX](formats/VHD.md) |
| DMG | `core::evidence::image::dmg` → vendored `udif` + `hfsplus` | UDIF 容器与 HFS+；打开时校验数据分叉与主校验和，主分区由 `udif::PartitionReader` 按块表即时解码，不预先解压、不生成临时文件；读取完整覆盖的压缩块直接解码进调用方缓冲区（大读取最多四路并行），只读到一部分的块解码一次进 32 MiB 的块缓存；块表重叠、越出分区或文件以及 ADC 块在打开时拒绝，解码失败的块按读取故障记入坏区 |
| Xiaomi HDR1 firmware / UBI | `core::evidence::partitions::xiaomi_firmware` + `filesystem::volumes::ubi` → `vendor/ubidump` | HDR1 旧版与扩展分段表按字节寻址；UBI 命名卷重组为可读文件，内嵌 SquashFS 通过有界 seek 读者浏览，原始容器字节保持不变；边界见 [UBI](formats/UBI.md) |
| Android / MIUI backup | `core::evidence::readers::mi_bak` | `.ab` / `.bak` 解码为逻辑 TAR 树，原始字节源仍保留备份头和压缩数据；见 [Android 备份](formats/ANDROID_BACKUP.md) |
| LDBK | `core::evidence::readers::ldplayer_image` | 解包后按多分区盘处理 |
| TAR / TAR.GZ / ZIP / 7Z / folder | 逻辑证据源 | 无分区表，暴露为合成只读文件树 |
| PhysicalDrive | `core::evidence::physical_disk` | Windows 物理磁盘，通常需要管理员权限 |

ZIP 成员名由 `zip_image::names` 解读，检材与 ZIP 预览共用。没有标明为 UTF-8 的名称使用写入系统的代码页，
压缩包不记录是哪一个，因此按整个压缩包的这类名称一起识别：GBK、Big5、Shift_JIS、EUC-KR 与 CP866，
很短的中文名分不清时按 GBK；其余交给 `zip` 库按 CP437 读取，西文名称因此正确。解码后的名称同样不能指向压缩包之外，
不构成字符的字节写成替换字符加十六进制值，不同的名称不会列成同一个。

ZIP 与本机目录检材中的小米 `.bak` / Android `.ab` 复用 `readers::mi_bak`，跳过小米前缀并
解析 Android Backup 头。ZIP 加载时 `tar_image::index_tar_stream` 流式扫描备份的 TAR，只保留
条目元数据，`zip_image::bak` 将条目投影到原成员路径下；首次读取某个备份的内容时才把它解码为
自动清理的临时 TAR（`TarImage`），解出的条目与投影逐条一致才对外提供读取与流式导出。
本机目录检材在加载时生成临时 TAR。解码后的偏移不作为原 ZIP 的数据位置。
未识别、加密、解码失败或超出条目上限的备份保留原始文件节点；ZIP 成员完整读取、
CRC 与逻辑长度核对、TAR 流读完且压缩尾部校验成功后才发布目录。格式与外部参考见 [小米备份](formats/MIUI_BAK.md)。
案件内的 `image_load` 把检材缓存目录（`EvidenceCache::Directory`）交给打开器：
`zip_image::bak::listing` 把流式扫描得到的投影存为 `cache/zip-backups.zst`，按 ZIP 长度与
候选成员的路径、目录序号、本地头偏移、CRC-32 和大小绑定。再次打开时直接投影清单，不再扫描备份；
还原的备份参与证据指纹的值与流式扫描相同，案件索引照常复用。

分区识别不能仅凭首扇区末尾的 `0x55AA` 判断 MBR：NTFS 等卷引导扇区也含此标记。
MBR 解析先校验四个分区项的启动标志（`0x00` / `0x80`），拒绝将引导代码或提示文字解释为分区表；
未匹配分区表的镜像继续通过整卷文件系统探针识别，因此直接从 NTFS 卷起始位置采集的 E01 也可浏览。
整卷探针及扇区几何重试均无匹配时，`DiskImage` 使用 `evidence/partitions/recovery.rs` 探测非零偏移的文件系统，
结果使用 `recovered` 标记，没有磁盘或分区 GUID。APFS 的系统与平台探测沿用文件树的容器内卷根。
探测范围和校验条件见[格式与读取器](formats/README.md#缺失分区表)。

GPT 由 `evidence/partitions/gpt` 的统一 Rust 路径读取主备头和完整条目数组。头结构与两项 CRC
有效的副本优先；损坏恢复保留告警，原始类型 GUID、属性、槽位与名称不因文件系统细化而丢失。
磁盘 GUID 与分区来自同一次选表；完整范围必须在源和声明可用区内，u8 分区 ID 不回绕。
没有权威几何的源可根据有效 GPT 推断 512/1024/2048/4096 字节扇区，已知容器/物理盘几何保持不变。
公开读取接口、恢复边界和完整 libvsgpt 对照见 [GPT](formats/GPT.md)。

Docker / OCI 归档解析同时支持 descriptor 直接指向 image manifest，以及多架构导出中递归嵌套的
image index（最多 8 层）。当归档包含多个候选时，优先选择 blob 实际存在、非 attestation 且匹配当前
CPU 架构的 manifest；同时存在 `index.json` 与 `manifest.json` 的混合归档在 OCI 图不完整时可回退旧式
manifest。`.tar` 加载先建立一次普通 TAR 成员索引，确认容器标记后把同一个 mmap 和成员位置交给 Docker
合层器；各层建索引通过 seek 跳过文件体，只读取 tar header，避免重复扫描外层归档或读穿层内文件内容。
每层的解压与 header 索引在各自的 worker 上并行完成，只有合并按层序执行。解压后不超过 16 MiB 的层留在
堆上，更大的层流式写入关闭即删的匿名临时文件后映射，多 GiB 的层既不需要一次性大分配，也不常驻内存。
合并时非目录覆盖低层目录会连同其子树删除，目录覆盖目录保留低层子项；硬链接取目标的大小与数据；层 tar
缺少父目录条目（部分构建工具只写改动的文件）时补出隐式目录，这些文件因此能从目录树到达。目录列举跳过
子目录的子树，文件支持按偏移随机读取（`docker:` 节点的 `read_range_direct`）。

`.tar.gz` / `.tgz`、Docker / OCI 的 GZIP 层与小米 `.bak` 中的 GZIP payload
使用 vendored `gzipf` 完整消费拼接成员并校验所有 CRC / ISIZE。TAR / 备份与超过 16 MiB 的
Docker / OCI 层解压到自动清理的临时文件，压缩层保留 8 GiB 解压上限；校验成功后才发布
文件树或开始备份提取。原证据路径保留，损坏 tar.gz 沿用原始字节 RAW 探测
回退。宿主接入、限额和验证边界见 [GZIP](formats/GZIP.md)。

普通磁盘镜像中的 Docker Engine 数据由 `core::filesystem::docker::host_docker` 惰性探测：只检查 Ext4 分区与 LVM 内的
Ext4 逻辑卷是否存在 `/var/lib/docker`，把发现的容器作为磁盘根下的“Docker 容器”合成节点。首次展开
某个容器时，`core::filesystem::docker::host_docker_overlay` 才解析 overlay2 的 `lower` 链（containerd 镜像存储见下），并按从底层到 init/可写层的
顺序组合目录；字符设备或扩展属性 whiteout 会删除低层路径，`overlay.opaque=y` 会遮蔽低层目录内容。
字符设备 whiteout 要求设备号为 0:0：Ext4 把设备号存在 `i_block[0]`，需要新编码时存在 `i_block[1]`，两者都为零才算。
探测与合层对随宿主增长的共享目录（`image/overlay2/layerdb/mounts`、`overlay2`、`overlay2/l`）只读一次目录项，
按名字查找时只读命中的 inode（`core::filesystem::docker::ext4_directory`）；合层时每个条目只读一次 inode，扩展
属性只在原始 inode 带属性表或属性块时读取，删除低层子树按连续的键区间进行，不逐条扫描已合并的全部条目。
合层节点保留实际 Ext4 inode 作为内容来源，因此现有读取、预览、哈希、导出和数据段定位无需新增 IPC；
`FsSession` 内的读取、属性、范围读取与流式读取都先映射到底层节点，复用会话已打开的 Ext4 卷。
探测与每个容器的合层索引在 `EvidenceSession` 内缓存，源镜像始终只读。文件列表通过 `fs_docker_prepare`
先探测可复用状态；首次分析只准备点击的容器。`core::filesystem::docker::mapping_cache` 负责版本化、带检材指纹的来源映射，
仍写入案件 `evidence/<uid>/cache/docker/*.zst`；格式版本 2 只保存条目，子项索引在加载时重建，读取时整段解压后
再解析。文件树只返回自己的节点、父节点和路径。
使用 containerd 镜像存储（Docker Engine 29 起新安装的默认值）的宿主没有 `image/overlay2/layerdb`，容器层是
containerd overlayfs 快照器的快照。缺少 overlay2 元数据的容器才去读 `/var/lib/containerd` 或
`/var/lib/docker/containerd/daemon` 下的 `io.containerd.snapshotter.v1.overlayfs/metadata.db`：
`core::filesystem::docker::bolt` 只读解析这个 bbolt 文件（元页校验、分支/叶/溢出页、内联桶，页环与越界报损坏），
`core::filesystem::docker::containerd` 在 `v1/snapshots` 中按 `<命名空间>/<序号>/<容器 ID>` 找到容器的可写快照，
沿 `parent` 经 `<容器 ID>-init` 直到镜像底层，`snapshots/<id>/fs` 即各层目录，之后按同样的 whiteout 与 opaque
规则合层。`config.v2.json`、运行时文件与持久化索引沿用 overlay2 容器的路径。
`core::catalog::host_docker_index` 把这些节点建成该容器的卷索引，经 staging 发布到
`evidence/<uid>/volumes/<卷名>/`。来源映射的格式、版本、指纹校验和原子替换保持原契约。
物理卷的 `vol_id` 保持不变，容器根排在物理卷之后；枚举容器元数据不触发其他容器合层。
映射采用同目录临时文件、刷盘后原子替换，索引发布后任务才成功。相同容器的准备
串行执行，失败可重试；无案件时仅保留会话结果。重新打开案件后，状态查询和内容读取惰性恢复映射，
目录浏览直接查询已落盘索引；指纹或格式版本不匹配、文件缺失/不可读、索引不完整时重新准备。
Dokan 挂载层直接解析
`host-docker:` 合成根和 `host-docker:<container-id>:` 容器根，避免为定位挂载节点先遍历物理分区；
两种视图均标记为大小写敏感的只读 `DOCKER` 文件系统，可由文件列表右键挂载为盘符或 NTFS 文件夹。
前端只在用户首次进入或展开 `host-docker:<container-id>:` 时触发合层，并在目录树显示不伪造完成比例的
紧凑加载条；子项计数的后台预取会跳过尚未合层的容器根。容器根属于导航与挂载入口，不参与“隐藏
空目录”判定；进入容器后，普通目录仍沿用已有空目录过滤规则。

### EWF 读取器

`core/evidence/readers/ewf_image.rs` 把 ewf-forensic 仓库的纯 Rust `ewf` 读取器适配为
`ImageSource::Ewf`，不加载 libewf。`EwfAcquiryInfo` 提供采集元数据，分卷路径、大小及
时间戳用于长任务的证据稳定性检查。v1 使用延迟块表和有界缓存，v2 使用
上游的完整块表。缺失分卷在打开时拒绝，解码 / 校验故障交由 tolerant read
层报告。上游版本及本地补丁见 `src-tauri/vendor/ewf/LOVELYCARVE.md`。

至少 1 MiB 的 EWF 读取绕过解码块 LRU，按最多四个较大的任务并行解码，直接填入
调用方缓冲区的互不重叠区间；同一分卷中首尾相接存储的块合并为一次按偏移读取
（每次至多 2 MiB）。小范围读取继续复用缓存，缓存页共享而不复制。每块在一次 zlib
调用中直接解压到页面，保留每块校验、长度检查及原有坏区审计。源盘哈希仍按逻辑偏移
顺序把完整解码字节流交给各算法；解压吞吐的提高不等于所有算法等比例加速，MD5、SM3
等算法本身仍可能限制整条流水线。

`ImageSource::Ewf` 不再给读取器加锁：读取器经 `&self` 按偏移读取，导航、预览与后台
哈希等并发读取各自解码。Windows 对同一同步文件句柄上的读取逐个排队（即使每次读取
自带偏移），因此按路径打开的分卷在所有句柄都忙时按路径再打开一个句柄（每个分卷至多
32 个），且仅在文件长度、修改时间与创建时间仍与打开时一致时使用；单线程读取只用
一个句柄。所有句柄都忙时，读取在按线程分配的句柄上等待，不全排在第一个句柄上。
不足 1 MiB 的读取逐个读取 32 KiB 的块，读文件的次数多，所以句柄上限比下文 QCOW2 与 AD1
的高。

QCOW / QCOW2 与 AD1 的读取器同样由很多线程共用（`ImageSource::Qcow2` 与 `Ad1Image`
各持有一个）。按路径打开的 QCOW 镜像及其父链中的每个文件是 `qcow2::ImageFile`，AD1 的
每个分段是 `ad1` 内部的 `SegmentFile`，做法与 EWF 分卷相同，每个文件至多 16 个句柄。positioned-io 为
`File` 实现的读取在 Windows 上每次都映射一个文件视图、先查询文件长度，QCOW2 因此不再
经由它读取。VDI 读取器经 positioned-io2 读取，它为 `File` 的实现与此相同；`ImageSource::Vdi`
也由很多线程共用一个读取器，宿主因此把 `qcow2::ImageFile` 包装成 positioned-io2 的 `ReadAt`
交给 `vdi`（`core/evidence/readers/vdi_image.rs`）。整个文件只映射一次的方案也测过：页面已在进程中映射时更快，但单遍读完镜像时
大量时间耗在缺页上，读取出错时还会直接终止进程，所以没有采用。

VMDK、VHD / VHDX 与 PMFX 的读取器需要 `&mut self`，`ImageSource` 为每份检材持有
一个读取器池（`core/evidence/readers/reader_pool.rs`）代替原来那把锁：读取先用空闲
实例，所有实例都忙时按路径再打开一个（每份检材至多八个），新实例仅在全部源文件的
快照仍与打开时一致时使用，第一次打开失败后不再扩容；检材内的镜像不能重开，只有一个
实例。每个实例有自己的文件句柄与缓存，单线程读取只用第一个实例。streamOptimized
VMDK 的压缩 grain 与 PMFX 的压缩块各在一次 zlib 调用中解压，输出以一个 grain / 块为界。

按块压缩的读取器不为每块新建解压器与缓冲：EWF、AD1、QCOW2、DMG、streamOptimized VMDK、
APFS / HFS+ 的 decmpfs 压缩文件与 btrfs 的 zlib / zstd 区段，每个线程保留一个 zlib
inflater（或 LZFSE、zstd 解码器）与存储字节缓冲，每块只重置；PMFX 读取器需要
`&mut self`，由读取器实例保留。新建一个 zlib inflater 在宿主使用的 zlib-rs 后端下就是
一次约 45 KiB 的分配，超出 Windows 进程堆的无锁小块范围，很多线程同时解码时在堆锁上
排队，CPU 大半空闲，16 个以上的线程反而不如 8 个；LZFSE 环形解码器每块还要分配 640 KiB。
线程保留的缓冲有上限（多为 2 MiB），超出的用完即释放。

源盘哈希、文件摘要和全局搜索结果的 MD5 统一使用 `core/common/hash.rs` 导出的
`fast-md5` 后端；x86_64 / aarch64 使用内联汇编，其他架构使用库的 Rust 回退实现，
不引入哈希 DLL。SHA-1、SHA-256 与 SM3 沿用原有实现。RustCrypto `md-5` 仅用于
测试和探针中的独立对照；MD5 块边界、填充边界、空更新及多算法流水线有回归覆盖。

### 加密卷的会话视图

`core/evidence/crypto/encrypted_image.rs` 是 BitLocker、LUKS、VeraCrypt 与 FileVault 共用的解锁入口，
接入 vendored `bitlocker-core`（`crypto/bitlocker.rs`）、`luks-core`、`veracrypt-core` 与 FileVault 读取器。
凭据是 `crypto::credential::UnlockCredential`（密码、恢复密码、BEK、主密钥 / FVEK+TWEAK、VMK、明文密钥），
`UnlockCredential::opens` 决定各格式接受哪些凭据，不适用的凭据和选项在读取前以 `invalidInput` 拒绝。
VeraCrypt 没有签名，区域长度必须是检材扇区大小的整数倍。BitLocker 与 VeraCrypt 系统分区的明文总是单个卷，按卷首识别文件系统；
LUKS / VeraCrypt 容器与整盘视图 / FileVault 的明文按磁盘检测分区。
`EvidenceReader` 对源 `DiskImage` 持有弱引用，限制在用户指定的分区或字节区域内；
读取拒绝有损坏区域记录的密文。解锁后通过现有 `SectorSource` / `from_assembled`
建立按需解密的镜像，`source_format=decrypted`、路径 `decrypted://<uuid>`，
不生成整卷明文临时文件。`DiskImage.derived` 记录父镜像以支持递归卸载。

明文源（`crypto/plaintext.rs`）不加锁：四种格式都按偏移读取密文（BitLocker、LUKS、FileVault
的 `read_at_shared` 与 `ReadAt`，VeraCrypt 的 `veracrypt::ReadAt`），在读取线程上解密，并发读取同一
解密视图互不等待。一次读取中存储上首尾相接、处理方式相同的扇区用一次源读取直接读入调用方缓冲区并
原地解密（BitLocker 在元数据清零区、卷头重定位、加密尾界和 EOW 位图处切分），只有首尾不完整的扇区
经过暂存；至少 2 MiB 的读取拆成至多四个 rayon 任务（每个至少 1 MiB，边界按 64 KiB 对齐），父检材收到的
仍是大块读取（EWF 对至少 1 MiB 的读取并行解码、绕过块缓存）。
`SectorSource::read_into_traced` 让明文直接写入 `DiskImage::read_into` 的缓冲区。XTS 用 vendored
`xts-mode`，每批 32 块交给 AES 后端并行处理；CBC 复用解锁时扩展的密钥调度；BitLocker 0x8000 / 0x8001
的 Elephant diffuser 用 vendored `elephant-diffuser` 按字处理，不再逐字取模。

`commands/evidence/encrypted_volume.rs` 提供 `encrypted_volume_unlock`、`bitlocker_inspect`、`bitlocker_scan_memory` 与 `filevault_inspect`；解锁使用资源调度和
`encryptedVolumeUnlock` 任务生命周期事件；注册结果前再次确认父镜像仍在当前会话。
`image_load` 对解密路径只执行已注册会话查找，不写入案件检材清单。
解密视图与卷影副本统一记为 `DiskImage.derived`（`DerivedImage::Decrypted` / `ShadowCopy`），
卸载父镜像时一并卸载。
LUKS2 在 KDF 前通过 `core/evidence/crypto/luks_metadata.rs` 校验头部大小、校验和、数据段和 keyslot
范围及支持的布局；上游 reader 的密文读取改为严格读取，越界/截断均报错。
解锁参数不实现 `Debug` / `Serialize`，结果不包含凭据或主密钥。
LUKS 扇区密码套件由 vendored `sector_cipher` 统一分派，密码槽与数据段使用同一只读路径；
支持 AES CBC/ECB/XTS、Blowfish/Serpent CBC/ECB 和 ARC4 ECB，LUKS2 的 area key 与卷主密钥独立。
`masterKey` 凭据通过同一命令/任务建立会话，验证摘要后才暴露明文；凭据和恢复的主密钥缓冲区在释放时清零。
完整算法、IV、36 个 libluksde API 对照及边界见 [LUKS](formats/LUKS.md)。
VeraCrypt 的卷头、PIM、PRF 和密钥文件选项及结果字段在 `core/evidence/crypto/veracrypt_volume.rs`：
密钥文件在宿主读取并混入密码，读取器错误按 `Failure` 分类。`veracrypt-core` 在全部核心上并行派生头部密钥、
每 1024 次迭代检查取消，并通过 `unlock_with_progress` 把派生任务数报告给任务中心。系统加密卷头位于磁盘第 62 扇区，
此时 `EvidenceReader` 覆盖整份检材，明文为所选分区（`source_range`）或整盘视图。格式能力与边界见 [VeraCrypt](formats/VERACRYPT.md)。

### 卷影副本（VSS）的会话视图

`core/evidence/vss_image.rs` 接入 vendored `vsc-core`（`src-tauri/vendor/vsc`，来自 SecurityRonin/vsc-forensic）。
`list` 逐个检查 NTFS 分区，读取卷内 0x1E00 处的 VSS 头与 catalog；命令层同时列出各已解锁分区明文视图中的 NTFS 卷，
按创建时间（最早在前）列出卷影副本的存储区 ID、卷影副本 ID、创建时间、属性和计算机名；
有 VSS 头而无副本的卷也会列出（未创建或已被删除）。`open` 为所选副本构建该存储区及所有更新
存储区的块映射（`vsc::SnapshotLayout`），以 `SectorSource` 按需重建快照时刻的卷：
当前存储区没有的块依次向更新的存储区查找，再回落到当前卷，规则与 libvshadow 一致。
重建结果通过 `from_assembled` 注册为会话镜像，路径为
`vss://<父镜像 ID>/<分区>/<存储区 ID>/<标签>`，`source_format=shadow_copy`，
`ImageInfo.shadow_copy` 携带来源；镜像只在内存中按需重建，不生成临时文件。

读取父镜像时遇到坏区记录或短读即报错，不把补零的字节当作快照内容；父镜像关闭后快照读取失败。
存储区元数据损坏（越界、记录类型不符、链重复）时拒绝打开该副本。`commands/evidence/shadow_copy.rs` 提供
`shadow_copy_list` 与 `shadow_copy_open`；后者登记 `shadowCopyOpen` 任务、采用随机 I/O
资源调度，注册前确认父镜像仍在会话中，同一副本已打开时复用原会话。`image_load` 对 `vss://`
路径只查找已注册会话，不写入案件检材清单；RAID 检测不把卷影副本当作候选成员。
前端由 `useShadowCopies` 读取列表，镜像信息页在对应分区行显示副本数（有 VSS 区而无副本时显示「无卷影副本」），
展开后由 `ShadowCopyList.vue` 列出副本，打开后在新标签页浏览；任一分区解锁后重新读取列表。
CLI 的 `vss ls` / `vss open` 在同一进程（案件后台进程、shell 或 batch）中保留父镜像与副本。
读取器公开 `store_blocks` / `store_ranges` 原始枚举和 `Snapshot: Read + Seek`；完整 API 对照与
验证边界见 [VSS](formats/VSS.md)。catalog 损坏或循环时报错而不是返回部分列表，存储头整块读取并校验。
原始 catalog 尺寸保留用于调查，布局尺寸独立求值；异常时要求主备 NTFS 几何一致。

### 检材内的镜像（嵌套检材）

检材中的镜像文件可不经导出打开为检材。`core/evidence/nested.rs` 定义 `NestedFile`（按偏移读取一个文件的逻辑字节）
与 `NestedDirectory`（按文件名找同目录的伴随文件），以及路径 `nested://<父检材 ID>/<目录节点>/<文件节点>/<文件名>`：
节点 ID 十六进制编码，经 `evidence_path_key` 大小写折叠后仍可解析，文件名只用于显示。`core/filesystem/nested_file.rs`
为每个嵌套容器起一个工作线程，持有父检材会话与一个 `FsSession`：卷句柄在整个容器读取期间复用；读取走
`read_range_direct`，不支持随机读取的文件系统明确拒绝。每次读取在父检材的读故障收集范围内执行，父检材合成了补零字节时读取失败，
内层读取器因此只把受影响的范围记为内层镜像自己的 `BadRegion`（RAW 以扇区为单位，EWF 以 chunk 为单位），不解码伪造的字节。
工作线程持有父会话的强引用，最后一个文件句柄释放时退出；`remove_image_runtime` 先卸载 `nested_origin()` 指向它的子镜像。

`core/evidence/image/nested_open.rs` 按本机打开器的顺序识别格式：EWF 经 `SegmentSource::Backing` 交给
`ewf::EwfReader::open_sources_lazy`（v1 按需页表、v2 全表），分段名按 `discover_segments` 的规则在同目录中查找；
分段 RAW 沿用 `smraw` 的命名族规则并要求从第一段打开；VMDK 二进制文件直接解析，文本描述符的区段经
`VmdkFileReader::open_descriptor` 的打开回调读取，快照父链按 `parentFileNameHint` 在同目录查找；VHD 经 `open_reader`，
VHDX 的差分父盘、QCOW 的 backing 文件同样在同目录解析；VDI 走 `positioned-io2`。DMG 与本机一致按块表即时解码主分区，块数据经父检材的范围读取取得。
需要整文件映射或自行打开主机文件的逻辑容器（ZIP、7z、TAR、AD1、Android 备份、CUE、Parallels、PMFX）与加密 QCOW
以 `unsupportedFormat` 拒绝。嵌套镜像的 `ImageInfo.nested` 记录来源，`on_disk_bytes` 为打开的容器文件之和，
`source_file_stability_snapshots_at_open` 返回父检材的源文件快照，所以哈希与导出期间父检材源文件变化同样以 `sourceChanged` 失败，
检材指纹也随之变化。

`image_nested_path` 校验父检材已加载、有源字节且不是会话镜像（解密视图、卷影副本中的镜像无法从案件重新打开，暂不支持），
返回路径；打开仍走 `image_load`，因此任务、进度事件、标签页与案件登记都与普通检材相同。`image_load` 遇到 `nested://`
路径时先解析父检材：已加载即复用，否则按案件检材记录先加载父检材，同一条加载链中出现回环则拒绝；父检材只剩离线索引时，
嵌套检材按自己的已发布索引离线浏览。案件 `EvidenceRef.parent_image_id` 由路径推出，`case_evidence_remove` 先移除
在其中打开的检材（递归），再移除父检材。CLI `evidence add --nested <地址>` 把地址解析为文件与所在目录后走同一路径。

### AD1 逻辑镜像

`core/evidence/readers/ad1_image.rs` 接入 vendored `ad1-core`（`src-tauri/vendor/ad1`，来自 SecurityRonin/ad1-forensic）。
AD1 是 FTK Imager 的逻辑镜像（「Custom Content Image」），不是扇区镜像：一棵项目树、每项的元数据
（时间戳、MD5/SHA1）和按块 zlib 压缩的文件数据，可分成 `.ad1`、`.ad2`… 多个分段。打开 `.ad1` 时解析
整棵项目树，并要求头部声明的分段都在；直接打开后续分段会提示改选第一段，加密的 ADCRYPT 镜像明确拒绝，
扩展名是 `.ad1` 但内容不是 AD1 的文件按 RAW 打开。

`volumes/ad1.rs` 的节点 ID 是 `ad1:`（合成根）和 `ad1:<序号>`（深度优先序号；AD1 允许同名的兄弟节点，
所以不用路径）。每个 zlib 块可以单独解压，`FsSession::read_range_direct` 因此支持随机读取，只解压范围覆盖
的块；整文件流式读取在解出的字节少于声明大小时报错，不会产出看似完整的哈希或导出。AD1 的时间戳不带时区，
与 FAT 一样按 UTC 显示：修改、访问时间照常映射，0x09 键按 AD1-tools 的解释作为元数据变更时间
（`mft_changed`），不当作创建时间。

各分段按顺序映射成连续字节，十六进制视图和镜像哈希读取的是原始分段数据；打开时记录每个分段的大小与
时间，出具哈希或导出前据此检查源文件是否变化。读取器改为定位读取，`Ad1Reader` 是 `Send + Sync`，多个线程
共用一个实例，Windows 上各分段在所有句柄都忙时按路径再打开句柄（见「EWF 读取器」）；目录树遍历用两个
8 KiB 预读窗口，代替逐字段读取。

## 取证读故障审计

`image_load.rawReadMode` 默认为 `strict`。显式 `force` 通过 `image/forced_raw.rs` 与
`smraw::RawImage::open_forced` 把普通文件作为所选起点的 RAW 连续前缀，以 positioned I/O
惰性打开段；跨容量读截短、短读返回前缀，完全越界明确补零并报告绝对偏移的 `BadRegion`。
`OpenSectorSource` 的非缓存读取也保存探测阶段的坏区。该模式只在当前会话有效并进入证据指纹，
`ImageInfo.raw_read_mode` 明示模式；哈希、导出的源稳定性和最终长度校验继续生效。
发现规则、一次性容量警告与 Windows 单次重试见 [SMRAW](formats/SMRAW.md#不完整-raw-的强行读取)。

E01、VMDK、VHD/VHDX、PMFX 等容错后端遇到源读取错误时，先沿绝对源盘的 512 字节扇区边界二分失败范围，
成功的子范围保留原始字节，只有缩小至单个扇区后仍失败的范围才补零；非对齐请求只补零该扇区与请求的交集。
失败调用已写入的字节不会直接采信，必须重读或明确补零。待重试范围按顺序处理，可读范围恢复整块读取，避免逐扇区
重试整个剩余缓冲区造成二次方读取开销；压缩块无法解码时，该块内所有不可读扇区均会报告。补零的绝对源盘区间记录为
`BadRegion`。`image_bad_regions` 返回当前镜像与活动案件中持久化的合并报告；源盘哈希、RAW 镜像导出、
单文件哈希、单文件导出、目录树导出和 ZIP 目录导出都会在成功结果中返回 `bad_regions`、`synthetic_bytes` 和
`read_faults_detected`。文件/目录导出使用一次导出操作内的读故障收集作用域，报告的是该操作实际通过
`DiskImage::read_range` 命中的源盘坏区；它用于审计导出结果是否包含合成零字节，不表示逐个输出文件的
逻辑偏移到物理坏区映射。

CLI `cat` 在一次性命令、batch 与案件后台进程中都拒绝把有读故障的字节流报告为成功：返回
`readFaultsDetected` 错误，结构化错误的 details 保留本次操作的审计报告。stdout 可能已经写出字节，
消费者必须检查退出码并丢弃失败输出。文件摘要继续容错返回并附带同一报告，CLI 把含补零的摘要和导出判为不完整结果
（照常输出，标准错误警告并以 2 退出）；桌面不将含补零的摘要写入不带审计字段的缓存／存档。

重组的 md 阵列与跨 PV 逻辑卷由组合读取器经 `from_assembled` 注册，成员的补零区间通过
`SectorSource::read_traced` 逐层上传：`WholeDiskMember`、`LinearLvSource` 与各级别读取器
（`core/evidence/raid/source/`）把成员偏移换算成自己的逻辑偏移，`ImageSource::Assembled` 再把它们记入重组镜像
自己的坏区表。因此重组镜像的源盘哈希、RAW 导出和文件导出与普通检材一样返回上述三个字段，严格读取策略同样
生效，叠在阵列上的解密视图与卷影副本也会拒绝这些区间。成员读取走 `DiskImage::read_range_traced`：成员镜像
照常记录自己的坏区，但成员偏移的区间不会混入读取重组镜像那次操作的收集作用域。新的组合读取器必须实现
`read_traced`，否则成员的补零会在这一层被当作真实字节。

有冗余的级别把成员补零的字节视同缺失：RAID1 与 RAID10 改读其他副本，RAID4/5/6 按校验重建，与 md 处理成员
读错误的方式一致；只有没有可信来源能提供的字节保持为零并按逻辑偏移记为坏区，重建不拿补零字节参与运算。
每个重组设备第一次这样改读或重建时记一条警告，之后记为 debug。

## 任务与事件

长任务应返回任务 id 或明确结果，进度通过事件发送，取消走 `task_cancel`。后端长任务统一注册到
`TaskManager`，注册守卫负责在成功、错误、取消和 worker panic 后自动清理。任务记录包含任务类型、可选的
镜像归属、状态（`queued`、`running` 或 `cancellationRequested`）和已运行时间。`image_unload` 会先取消该镜像的
全部关联任务并等它们停下，避免已捕获 `Arc<DiskImage>` 的后台工作在卸载后继续消耗 I/O 或读写已释放的临时文件；
停下的任务已进入历史，随后清除该镜像的历史时一并清除。全局搜索与时间线重建的运行登记（`RunRegistration`）在
任何退出路径上移除，不会残留「运行中」。

每个任务还带一份任务中心视图（`TaskView`：对象片段、阶段、进度、计数、标签与标志），由命令经自己的登记
填写（`TaskRegistration::update`，或按 id 的 `TaskManager::update` / `emit_progress`），并在最后一个登记释放前
报告结局（`finish` / `finish_with`：成功、失败附错误、取消）；没有报告结局就释放的任务按令牌状态记为取消或
中断。取消的任务立即让出 id，在 worker 停下前仍列为「取消中」。任务种类决定列出方式（`TaskKind::listing`）：
页面自己展示的短任务（预览物化、二维码、OCR、BitLocker 内存扫描等）和单个文件的哈希、类型识别与导出不列出；
加载、镜像哈希、镜像与目录导出、加密卷解锁、平台识别、快照与索引、Docker 合并、恢复文件导出结束后留在本次会话
的历史里（检材卸载时清除，
不属于任何检材的打开检材任务在切换案件时清除）；全局搜索、时间线与文件恢复扫描结束后由各自的存储列出
（搜索历史、时间线状态、内存中的扫描会话）。

`TaskManager` 发出 `task-lifecycle`（`phase`：`queued` / `running` / `updated` / `cancellationRequested` /
`finished`，`finished` 带最终快照与结局）和带进度的 `task-progress`（`unit`：`bytes` / `entries` / `attempts` /
`percent`、`done`、可选 `total` 与 `message`）。旧的领域进度事件仍保留给各自页面。

任务中心（`app/workflows/task_center.rs`）把插件任务与原生任务列为同一种条目 `TaskEntry`：id、检材、调度器的
状态词、是否取消中、是否自动触发、创建 / 开始 / 结束时间、进度、错误与可用操作，再加来源——插件任务带完整
任务行，原生任务带种类与视图，文件恢复扫描另带会话 id。`task_list(image_id?)` 列出运行中的、本次会话结束的、
各存储保留的原生任务与全部插件任务（不属于任何检材的任务总会列出），`task_status` 按 id 查一条，`task_cancel`
取消原生任务或 `plugin:<id>` 插件任务。启动时（`app/setup.rs`）把调度器事件、原生任务的生命周期与进度事件和
文件恢复会话的变化统一转成 `task-entry` 事件：`changed` 带条目、`removed` 带 id、`notice` 带调度通知。

`TaskManager` 还负责后台资源预算：哈希、镜像/目录导出、加密卷解锁与 BitLocker 内存扫描、二维码、媒体物化和
快照构建会先取得全局后台任务 permit；需要顺序读取镜像的任务还会取得按镜像的
semaphore，默认同一镜像最多一个顺序 I/O 后台任务。任务快照的 `resourceClasses` 会标明
`globalBackground`、`imageSequentialIo`、`imageRandomIo`、`cpu` 或 `gpu` 资源类别；
媒体物化和快照构建归入随机 I/O，二维码与全局搜索的命中文件哈希（`searchHash`）归入随机 I/O + CPU，OCR 在
CUDA 构建下归入随机 I/O + GPU，否则归入随机 I/O + CPU。资源获取按全局、镜像 I/O、CPU/GPU 的固定顺序执行，避免排队任务
提前占住同镜像 I/O permit。`fs_children`、`fs_flat_page`、`fs_stat` 等交互式读取不进入该后台队列；
自动识别平台（`autoDetect`）是有界的短探测，同样不取任何 permit，登记后立即运行，不排在快照构建之后。
单个文件的哈希、类型识别与导出（`fs_digest` / `fs_identify_type` / `fs_export`，任务种类 `fileHash` /
`typeIdentify` / `fileExport`）由调用方等着结果，也不取 permit；它们以调用方给的任务 id 登记，登记由阻塞
worker 持有，调用方离开（例如被中断的 CLI 客户端）后任务仍可按 id 取消，读取在下一个数据块处停下，取消的
导出不发布目标文件。

## 插件任务调度

`TaskManager` 管的是进程内的即时后台操作；插件分析任务另走一套持久化调度器
`core/extensions/task_scheduler/`，以案件台账 `case.db` 的 `task` / `task_followup` 表为持久化来源
（见「案件数据库」）。插件、分析器、触发方式、父任务与失败原因各是一列，只有 `params` /
`result` 是 JSON；线上形态 `SchedTaskRecord` 仍把前几项收在 `info` 里。插件实例只在进程内
登记，不落库。

```text
core/extensions/task_scheduler.rs      模块入口
├── config.rs               SchedulerConfig（LOVELYCARVE_TASK_* 环境变量）与 SchedError
├── model.rs                状态机 created/queued/running/success/failed/cancel/offline（旧案件另有 pause）、
│                           任务行与参数（目标、选项）、EvidenceTaskStatus 即时统计、SchedEvent 广播
├── store.rs                台账 task 表（调度器自己的 WAL 连接）；store_evidence.rs 负责
│                           检材主键映射、任务状态统计与 task_followup 收尾动作
├── functions.rs            Function 注册表：每个分析器 = 一个 function `<plugin id>/<analyzer>`，
│                           目标、产出的记录类型、触发、选项与画像事实取自包描述
├── scheduler.rs            绑定/崩溃恢复、调度循环、created→queued 派发、目标来源
├── lifecycle.rs            queued→running→发布→commit、OnTaskFinish、离线分流、进度回流
├── control.rs              创建（目标与选项校验）、取消、开始、重启、删除与证据上下线钩子
├── batch.rs                任务批次：一个插件在一个目标上的分析器各一条任务，参数带同一批次号
├── job_status.rs           每个作业的状态：分析器、目标、最近的任务与已发布的运行归并（CLI analyze status）
├── executor.rs             TaskRunner trait（执行、发布、清理）
├── dependence.rs           检材上线的首任务与按画像事实创建的后续任务
├── post_action.rs          PostActionWatcher：防抖、幂等、initFromDB 恢复
└── watchdog.rs             离线 / 进度超时巡检与恢复分流
```

**作业。** 一个作业是（function、检材、目标）：目标是识别出的系统 ID（系统级）、文件节点（文件级），
或整个检材（检材级，空串）。每个分析器是自己的作业，发布只替换同一作业的上一次运行，重跑一个分析器不动其他分析器的结果。
同一作业同时最多一条未终结任务（`single_instance`，默认开），创建时在同一写事务里检查，
命中时返回已有任务（`created: false`）；整个检材的作业另有台账的部分唯一索引 `task_single_active` 兜底。
任务参数 `params` 记录目标（`nodeId` / `fileName`、`systemId` / `targetLabel`）、按包描述校验过的选项与批次号 `batch`；
旧案件任务行里的平台、子项字段读取时忽略。

**批次。** `sched_task_batch_create`（`batch.rs`）为一个插件在一个目标上的分析器各建一条任务：不列出分析器时取
适用于该目标、非内部的全部分析器（系统目标按系统族，文件目标按扩展名）；每个选项只交给声明了它的分析器，
没有分析器声明的选项报错；全部目标校验通过才逐条插入，命中未终结任务的作业沿用那条任务。批次号只在 `params` 里，
台账没有批次表：调度、发布与重跑仍按单条任务，批次只供任务中心折叠与 CLI `analyze run --wait` 等待。
`batch_functions` 给出一批会包含的分析器而不建任务，CLI `analyze run --missing` 用它去掉作业已有已发布运行的分析器。

**作业状态。** `job_status.rs` 不读案件也不读检材：调用方传入检材的任务、已发布的运行（`run_outputs` 读 `records.db`）
与已知的目标，它按建任务的规则把分析器放到适用的目标上（检材级到整个检材，目标级到同类目标；文件级与内部
分析器只经它们的任务与运行出现），再归并每个作业最近的任务与已发布的运行。最近的任务未结束时它决定状态
（`running`、`queued`）；结束后有已发布的运行即为 `published`，没有时按最近任务的结局为 `failed` / `cancelled`；
两者都没有为 `notRun`，分析器不能调度时为 `unavailable`。目标是整个检材、任务与运行涉及的目标，加上调用方识别出的目标
（`KnownTargets::Detected`；`TargetCache::cached` 只取缓存，不触发识别）。CLI `analyze status` 一次性运行时只读案件文件，
因而只有前两种目标；`case status` 用同一份归并统计各检材的分析概况。

**生命周期。** `sched_task_create` / `sched_task_batch_create`（或证据上线、画像事实发布）写入 `created` 行 → 派发循环每 500 ms
按创建顺序派发 `created` 任务（`queued`），同时处于 queued/running 的任务不超过
`LOVELYCARVE_TASK_MAX_RUNNING`（默认 4，最大 32，不区分插件）→ 执行前置 `running`、写开始时间
→ `PluginTaskRunner`（`app/workflows/scheduler.rs`）为这次执行单独起一个插件实例（新的
`lc-plugin-host` 进程，内存上限取自包描述），按 `run_setup.rs` 准备运行（打开系统视图或检材视图、
解析声明的输入、补齐选项与画像事实、写暂存运行并登记分析器 `emits` 的记录类型）后发送 `run.start`，同一插件的多条任务因此并行
→ `run.progress` 只回流到这次执行：回报只更新内存登记并立即刷新看门狗计时，派发循环把最新百分比
落库（百分比变化即写、否则 1 s 节流），插件线程从不等待台账 → 运行返回后先把暂存运行发布到检材的
`records.db`（替换同一作业的上一次结果、写入运行实际打开的文件并投影时间线），再 commit `success`/`failed`，实例随后退出
→ OnTaskFinish：PostActionWatcher 计数、成功时按画像事实创建后续任务（见下）。每次状态或进度变化都
广播调度事件，任务中心把它转成 `task-entry`。

**目标。** 目标作用域的任务在一个按 id 选定的目标上运行：识别出的系统，或插件探测器找到的目标
（`params.systemId` 存它的 id）。目标来源（`set_targets_source`，生产实现在 `app/setup.rs`）给出
`state.targets`（`identify::targets::TargetCache`）里按检材缓存的系统，加上
`core/extensions/plugin/detect.rs` 用已安装插件包的探测器在检材视图与各系统视图里找到的目标；找到的目标随
探测器集合的键缓存，安装或卸载插件后再列出时重新探测。分析器按目标类型匹配（`SchedFunction::applies_to`：
`os.linux`、`os.*`、`app.chrome`），系统族不再有清单白名单。

**自动任务。** 证据首次登记或重新上线时，目标来源列出检材上的目标；每个自动触发、不等待事实（`requires`
为空）的分析器建首任务：检材级一条，目标级在每个适用的目标上各一条。任务成功后，等待它 `provides`
中事实的自动分析器、以及读取它产出类型的自动分析器在同一目标（或整个检材）上建任务，所需事实都要有成功的发布者；同一作业已有任务时
不再自动创建，自动链因此不会循环。失败或取消不建后续任务；文件级分析器只能手动。

**读取与依赖。** 分析器的 `reads` 在注册表构建时解析（`task_scheduler/read_graph.rs`）：每个读取找出产出方
（产出该类型或实现该特征、字段相符），必需读取没有产出方、字段不符或读取成环（Tarjan 强连通分量）的
分析器带 `unavailable` 原因，依赖它的分析器随之不可用。建任务时 `upstream.rs` 的 `Planner` 为读取范围
（目标 → 上级目标 → 整个检材，或检材上的全部目标）内没有已发布运行的产出方作业先建任务或沿用其未结束的
任务，把等待写进任务行的 `depends_on`（`12,15?`）；派发循环跳过等待未结束的任务，必需的产出方失败时把它
以“依赖未满足”结束。运行开始时 `run_setup` 固定范围内已发布的上游运行（`plugin/run_reads.rs`），
`records.read` 经 `result_read` 只读这些运行；发布时读过的运行写进运行 `profile` 的 `$reads`，
`record_query` 用 SQL（`json_each`）对照各作业当前的已发布运行算出 `stale`。

**宿主服务。** `plugin/run_context/services/` 按句柄或文件路由 `sqlite.*`、`text.*`、`plist.read`、
`registry.*`，只服务包描述 `requires.services` 声明的服务。SQLite 经 `preview/sqlite/sqlite_reader_vfs.rs`
的只读 VFS 按页读取检材（独占锁、关闭时不检查点，同目录的 `-wal` 一并读入），打开与解密与预览共用
`sqlite_preview::open_service_conn`；文本用 `text_decode::detect`，注册表用 `RegistryHive::typed_key`。
所有读取经 `RunContext::collect` 收集补零的坏区，服务打开的文件登记为运行的输入。
查询由 `services/sqlite/cursors.rs` 分页：语句在各页之间保持打开，放不进一个 LPP 帧的值读作 NULL 并记一条告警。
文件句柄与服务的读取都经 `run_context/evidence_reads.rs`：每次运行在专用线程上保留一个文件系统会话
（`filesystem/session_thread.rs`，嵌套容器共用），卷只打开一次；只能从头解码的文件（压缩归档的成员）解码一次，
32 MiB 以内留在内存，更大的放在随句柄删除的匿名临时文件中，同时最多 4 份。

**声明式插件包。** `plugin.json` 没有 `library`、分析器带引擎规则的包（`PluginManifest::declarative`）由
共用执行库运行：`library_path` 指向与 `lc-plugin-host` 放在一起的 `lovelycarve_declarative`，`PluginConnection::open`
在加载器的环境中写入 `LOVELYCARVE_PLUGIN_PACKAGE=<包目录>`；执行库（SDK 的 `declarative` 特性）读包目录的
`plugin.json`，把引擎变成分析器代码，报告与 `plugin.json` 相同的描述，握手照常核对哈希。检视不要求声明式包带库，
同版本的包以描述哈希判断是否同一构建。`app/workflows/plugin_try.rs`（CLI `analyze try`）用同样的 worker 与
`prepare_run` 在临时案件目录里运行一个包目录的分析器，读回记录后删除临时目录。`run.blob` 的上传由
`plugin/run_blobs.rs` 暂存为带 SHA-256 的临时文件，记录写入时由 `record_store` 存进该类型表的 `c<i>`
（字节）、`m<i>`（MIME）、`h<i>`（SHA-256）列。

SQLite 写入：调度器对台账的读写全部在阻塞线程池上进行，台账忙时不占用异步运行时；状态迁移在一个
`BEGIN IMMEDIATE` 事务里先校验当前状态再写（`TaskStore::transition` / `complete`），并行任务的提交、
控制面与看门狗同时改写同一行时以先写者为准，迟到的一方不覆盖终态；进度只更新仍为 `running` 的行。
检材的任务状态统计（PostActionWatcher 的「全部完成」判定）由任务行即时计算，不另存聚合。任务行的写入与其
调度事件广播在同一把顺序锁内完成，广播顺序等于写入顺序，前端不会在终态之后又收到旧的
"运行中"进度。`records.db` 的发布与删除、时间线增量投影各是检材自己库上的一个 IMMEDIATE 事务：
同一检材的任务同时收尾时在该库写锁上排队，不同检材互不等待；时间线水位取已有值与发布时间的较大者，
钩子乱序提交也只前进。

控制面：取消允许 `created/queued/running/pause/offline`，运行中的执行撤销 token 并结束这次执行的
`lc-plugin-host` 进程，同一插件的其他任务不受影响；迟到的旧结果被丢弃，暂存运行随之删除。任务不能暂停；
旧案件里处于 `pause` 的任务可以开始（从头重跑）或取消。重启终态任务会新建一条 `parentTid` 指向原任务的
任务，重启离线任务直接重排队；删除只接受终态，并删除该任务发布的运行及其时间线投影。移除检材时先取消它的
未终结任务（`withdraw_evidence`），删除检材行后任务随外键级联删除，调度器再逐条广播
`taskRemoved`（`forget_evidence`）。

看门狗按 `LOVELYCARVE_TASK_CHECK_INTERVAL`（默认 15 s）巡检运行中任务：超过
`LOVELYCARVE_TASK_UPDATE_TIMEOUT`（900 s）没有进度 → `failed` + `taskTimeout` 通知；该任务的插件
实例失效且超过 `LOVELYCARVE_TASK_OFFLINE_TIMEOUT`（60 s）→ `offline` + `taskOffline` 通知，再由离线处理器
分流：`auto` 任务重排队 `created`，手动任务判 `failed`。案件打开时把上一会话遗留的
`queued`/`running` 行置 `offline` 并走同一分流；案件关闭/应用退出时运行中任务置 `offline`。

PostActionWatcher 按检材登记创建/完成计数（案件打开时从台账恢复），某检材全部任务终结后启动
5 s 防抖，到期仍全部完成则广播 `allTasksFinished`，并执行 `task_followup.actions` JSON 里的
动作，全部成功后写 `done_at` 保证幂等；失败只记日志并广播 `postActionFailed`，下轮全部完成时重试。

前端：`src/lib/ipc/tasks.ts` 包装 `sched_*` 命令；任务行与通知来自任务中心（`useTaskEntries`，见「右上角任务中心
面板」），`useTaskCenter` 取其中的插件任务，并提供分析器清单、建任务与插件任务控制；`usePluginCatalog` 缓存插件包目录与各包的语言包，供任务、
快速分析、分析结果与设置页翻译插件声明的标签。右上角「任务中心」的任务页（`TaskCenterPanel.vue`）展示
分段任务、进度/剩余时间、目标系统与选项、错误与结果计数、取消/开始/重新分析/删除操作与最近通知，同一批次的多条任务
（`params.batch`）由 `model/taskCenterView.ts` 的 `foldBatches` 折叠为一行（状态取 `batchStatus`，已结束数 / 总数），展开后列出各任务；
文件列表右键「插件分析任务…」（`PluginTaskDialog.vue`）列出文件级分析器（扩展名匹配的在前），
有选项时先用 `AnalyzerOptionsForm.vue` 填写再提交。

**快速分析。** 「快速分析」页签（`QuickAnalysisPanel.vue`）先经 `sched_targets_list` 取检材上的目标，
在其中的系统里按检材记忆上次选择；面向的目标是所选系统、在它里面与整个检材里找到的目标
（`model/analysisTargets.ts` 的 `contextTargets`），列出适用于其中某个目标的目标级功能与全部检材级功能，按插件归并，插件按收藏 / 分类 /
耗时任务分组。所选插件声明了选项时，底栏上方用 `AnalyzerOptionsForm.vue` 编辑（`model/analyzerOptions.ts` 把同一插件各功能声明一致的选项合为一项，不一致的按功能分开）。确定时为每个所选插件在每个目标上调用一次 `sched_task_batch_create`（`useTaskCenter.createBatch`；目标级功能在适用的每个目标上带该目标的 `systemId`，检材级功能另成一批；只带不同于默认值的选项，`analyzerBatches` 在同一选项 id 取值不同时改为每个功能一批；
创建时不弹单条通知，结束后汇总一次）；所选插件在该目标上已有成功结果时先确认替换。「重新分析全部任务」
确认后对检材的终态任务逐个 restart、对离线或旧版暂停的任务 start。组装逻辑（`preprocessFunctions` /
`groupByPlugin` / `buildPluginGroups`）与勾选状态（`useQuickAnalysisSelection`，按插件 id）在
`useQuickAnalysis.ts`；收藏与系统记忆经 `usePersistedRef` 落 localStorage。

**分析结果页。** 侧边栏「分析结果」面板（`AnalysisResultsPanel.vue`）三段式呈现：

- 左侧目录（`analysis_result_tree` → `core/analysis/results/analysis_query.rs`，取自与 CLI `results ls` 相同的
  `result_read::published_types`）：检材 → 目标（识别出的系统、探测器找到的目标、分析的文件或整个检材，按目标 id 归并，
  较早运行记下的 `system` / `files` 类型与新的 `os.*` / `file` 归在一起）→ 分类 → 记录类型；
  每个记录类型节点对应发布它的运行（每个作业一份已发布运行，带运行 ID、分析器与告警数），数字徽标显示记录数，
  没有记录的类型只在运行留有告警时列出。节点名来自插件声明，按插件语言包翻译。旧版本 `analysis.db` 的结果
  （`legacy_query.rs`）以「旧版」节点并列，每个输入文件（或整个检材）成为一个目标。前端按运行 ID 合成 `run` 节点（`model/analysisResultView.ts`
  的 `analysisRunNodes`），用于打开运行概览。
- 中部记录表格（`analysis_records_page`）：按记录类型服务端分页（每页 100），列与字段类型来自记录结构，
  点击列头按列排序（时间戳按换算后的时刻），关键词检索标题与文本类列；分页固定结果树节点的 `runId`。
  列头的漏斗按值筛选（`AnalysisColumnFilterPopover.vue`）：清单来自 `analysis_record_values`，即该列在关键词与
  其他列筛选下的去重值与记录数；勾选的值作为 `filters`（每列 `{ column, values }`，同列为或、跨列为且，空串匹配
  空单元格）交给 `analysis_records_page` 在 SQL 中过滤。列表与 JSON 列的单元格是解析后的值，不提供筛选。
  导出 CSV 复用启动时的 run、排序与过滤条件，逐页读取全部记录并写原始值；结果数量或所属 run 变化、
  提前读到空页时停止并提示重试。
- 右侧详情（`analysis_record_detail`）：全部字段（含只在详情显示的字段）与来源，「定位源文件」按卷键与
  卷内路径（或节点）定位。
- 运行概览（`analysis_run_get`）：工具栏「运行信息」选中结果项所属运行的 `run` 节点时，主区域显示关键数字、
  各记录类型的产出（来自结果树节点，旧版结果没有审计也能显示）、告警、运行实际打开的文件、选项、画像事实、
  读不出的源字节与技术标识。
- 任务完成只把树标脏（`useAnalysisResults` 监听 `useTaskCenter` 的新 runId），面板激活
  （KeepAlive `onActivated`）时整树重拉。

## 插件运行时

插件运行时位于 `core::extensions::plugin`。插件包是包描述 `plugin.json`（插件在代码中声明、构建时由
`lc-plugin-host --describe` 从库导出；`manifest.rs` 按 SDK 的 `Descriptor::validate` 与宿主规则——识别的系统族、
`requires.host`、语义化版本——校验）、导出 C ABI（`lovelycarve_plugin_v1`）的原生动态库与 `locales/`（`package.rs`）；
只有 `plugin.toml` 的旧插件包被拒绝并提示用 SDK 0.4 重新构建。
`manager.rs` 发现、登记与重新发现插件包；`.lcpkg` 由 `package_archive.rs` 逐条目校验后读取或解包，
`package_inspect.rs` 只读出待安装的描述、摘要与和已安装版本的关系（不加载库），`package_install.rs` 校验检视时的
压缩包 SHA-256、解包到暂存目录、在 `lc-plugin-host` 中启动暂存的库核对 `plugin.hello`，通过后才原子替换；
拒绝原因是 `PackageRejection`，经 `app/error.rs` 映射为错误码并以 `context.reason` 交给界面。
`package_platforms.rs` 从库文件头判断插件包的平台（市场索引生成）。每个插件实例由随应用分发的
`lc-plugin-host` 子进程加载，宿主经 4 字节大端长度前缀的 MessagePack stdio 帧（协议 3）与之通信，
独立 reader/writer loop 支持双向嵌套 RPC（`client.rs`）。握手时校验库在 `plugin.hello` 中报告的描述，并核对其哈希与
`plugin.json` 的 `hash`（`PluginDefinition::verify_hello`）。插件 SDK、C ABI 定义、包描述、协议载荷、记录结构与 `lc-plugin-host` 在 `plugins/` Rust 工作区
（`plugins/sdk` 同时是宿主依赖；`sdk::bridge` 把入口函数接到 LPP 帧上，加载器与宿主测试的回环连接共用）。

分析运行（`run.rs`、`run_setup.rs`、`run_context.rs`）：每个任务一个专属实例；运行上下文持有这次运行的视图、
文件句柄、查找游标与记录写入器，服务插件的 `run.*` / `file.*` / `view.*` 调用，并按运行收集读故障。记录写入器只为
分析器 `emits` 声明的类型建表，其他类型的记录以 `UNKNOWN_RECORD_TYPE` 拒绝；运行上下文记下运行实际打开的文件
（声明的输入与经视图打开的文件，按首次打开顺序列出前 `MAX_LISTED_INPUTS` = 10,000 个，计数为全部），发布时写入审计。
`view.rs` 实现系统视图（系统卷在根部，fstab 与盘符挂载在挂载点）与检材视图（每个卷是以卷键命名的目录），
符号链接按视图根解析；视图目录列表经有界缓存（`directory_cache.rs`，最多 4096 个目录、65536 个节点）。
挂载到同一路径的多个来源叠加（`view/position.rs`）：目录合并，名称相同时先挂载的优先。
`identify::systems` 识别系统并组装挂载（`fstab.rs` 解析 fstab，`filesystem::volume_identity` 读取卷的
UUID 与卷标，`win_drive_letters` 读取盘符）；`identify::ios_layout` 找出 iOS 的数据卷与本地备份的各个域，
挂载到设备上的路径（`private/var`），只有数据卷的提取与已解锁的备份也成为 iOS 系统；`identify::targets` 定义目标（类型、id、显示名、所在系统与目录）
并按检材缓存系统与探测器找到的目标（`TargetCache`，卸载检材时清除）。`detect.rs` 在检材视图与各系统视图上
按 SDK 的 `DetectorDescriptor::find` 求值探测器（`DirectoryTree` 由视图的目录列表与 `stat` 提供，只看现存目录），
目标 id 是找到的目录在卷内的位置。运行准备（`run_setup.rs` 的 `place_target`）给系统目标打开系统视图，给探测器
目标打开所在系统的视图（在整个检材里找到的用检材视图）并以它的目录为根：声明的输入在该目录下解析，`run.start`
带上 `TargetInfo`（类型、id、显示名、`parent`、`root`）与可选的 `ViewInfo`，画像事实按检材、所在系统、目标本身
逐级覆盖（`record_query::profile_facts`）。插件拿不到证据路径，只能经视图、文件句柄与宿主服务读取。


插件的日志经 `lc-plugin-host` 写出的 stderr 行（`client/process.rs` 的 stderr 读取任务）进入原有 `tracing`
（target `plugin`），同时交给 `log_file::PluginLogStore`：一个专用写线程按插件追加到
`<exe 目录>/logs/plugins/<插件 id>.log`，单文件超过 8 MiB 时轮转为 `<插件 id>.log.1` 并保留一代。
写入只把行放入有界队列（4096 行）后立即返回，磁盘变慢不会阻塞插件调用，队列满时丢弃的行数会在
文件里补一条 `WARN`。日志目录由当前可执行文件路径确定，桌面和 CLI 使用相同规则，不随工作目录变化；目录不可写时明确告警，
不回退到 AppData。文件不放进插件目录，避免改变插件目录的 SHA-256 指纹（`fingerprint.rs`）。
退出时先关闭插件并收完 stderr，再在阻塞工作线程关闭日志队列、等待写线程排空。单条消息最多保留 64 KiB UTF-8 内容，
超长部分带截断标记；特殊或超长插件 id 的文件名附加摘要以免冲突。加载器的 stderr 行带
`ERROR` / `WARN` / `INFO` / `DEBUG` 前缀，落盘时据此还原级别，无前缀的加载器诊断记为 `HOST`。

插件**发现即信任**：清单合法的插件包初始即为可用（`Configured`），可直接探测、派发与分析；
没有批准步骤与禁用开关，插件目录 SHA-256 指纹仅用于设置页展示与版本标识（已加载的库不会卸载）。
加载失败的插件包连同原因列在 `plugin_list` 的 `rejected` 中。插件列表、重启、检视、安装、卸载与说明文档通过
`commands::extensions::plugin` 与 `src/lib/ipc/plugins.ts` 形成完整 IPC 链。安装是唯一的信任决定，因此检视在前、
确认在后，插件包中的代码在确认之前不运行。任务实例启动并占用库文件后计算它的 SHA-256，写进 `records.db` 的运行
记录（`run.library_sha256`，内置的 BCP 导入为空）。协议、安全边界与限制见 [插件协议](PLUGIN_PROTOCOL.md)。

插件市场位于 `core::extensions::plugin_market`：`index.rs` 定义并严格校验索引格式（format 1，未知成员即拒绝），
`source.rs` 解析索引地址、读取索引并下载插件包（测试用本地市场目录代替官方地址），`catalog.rs` 把索引与
已安装的插件比较，`generate.rs` 从一个目录的插件包写出索引。`PluginMarket`（`AppState.plugin_market`，启动时按
应用数据目录建立）只读取插件发布页的官方索引（`OFFICIAL_INDEX`），没有其他索引源；它缓存读到的索引并管理下载目录
（`plugin-market/downloads/<SHA-256>.lcpkg`）。市场浏览与发布页的安装请求读取同一份索引，要安装的版本不在缓存的索引中时先重新读取一次。
下载只保留大小与 SHA-256 都与索引一致的字节，再经插件管理器检视并核对 ID 与版本。HTTP 用 `reqwest` 与系统 TLS（Windows schannel），
没有镜像或回退。命令在 `commands::extensions::plugin_market`，前端经 `src/lib/ipc/pluginMarket.ts`。

## 自动识别平台

`core/analysis/identify/autodetect` 负责判定检材所属平台、证据类型与备份特征，再回写 evidence。
证据首次上线时由宿主建立内部首任务，手动重新识别通过 `autodetect_evidence` 命令执行。两条路径都登记为
`TaskManager` 的 `autoDetect` 任务（id `autodetect:<image id>`，同时进行的两次运行共用一份登记与取消令牌）：
识别在分区、逻辑卷与归档目录之间检查取消，镜像卸载或 `task_cancel` 后不再回写；登记释放之前把结论（平台、
厂商显示名、检材类型、是否备份）与结局报给登记，任务中心据此列出，同时广播 `autodetect-finished`（报告）或
`autodetect-failed`（`{image_id, error}`，`error` 与命令错误同形，取消为 `cancelled` 码）供镜像信息页使用。

```text
core/analysis/identify/autodetect.rs          数据模型（EvidencePlatform 词表 android/ios/windows/macos/linux/harmony/
│                           huaweihmos/othermobile/drone、DetectRoute、PartitionPlatform、AutoDetectReport）、
│                           三路分发器、分区/LVM 逻辑卷遍历、归档条目走查、聚合
├── fstype.rs               磁盘镜像路：文件系统类型门限、标志文件组全匹配与
│                           四平台复核（macOS→Windows→Linux→Android 短路）
└── backup.rs               归档/备份文件路：detectTar/detectZip 特征文件表、跳过扩展名表、厂商/大类
                            关键词、adb `ANDROID BACKUP` 魔数（含小米 .bak 前缀）、huaweicheck.json
                            品牌白名单、备份类型到平台与厂商的映射、显示名称
app/workflows/identify.rs      `autodetect_evidence` 命令 + 证据首次上线的后台首任务 + `autodetect-finished` /
                            `autodetect-failed`
```

三路分发：磁盘镜像路按会话的分区视图逐分区（已解锁的 BitLocker、LUKS、FileVault 与 VeraCrypt 分区与文件树一样取明文文件系统的
类型，其中的 LVM 经明文视图展开到逻辑卷；锁定的 BitLocker 单列）先按文件系统类型
选择标志文件组：NTFS → `/$MFT`、`/Windows/System32`、`/Users`、
`/Program Files`；HFS/APFS → `/bin /sbin /etc /var /usr /Applications
/System/Library/CoreServices/SystemVersion.plist /private/var/db/dslocal/nodes/Default/users`；
ext 系、UFS、XFS 与 Btrfs → `/boot /bin /etc/issue /home /usr /var`，
**全部存在**才算系统分区；再做平台复核：macOS 按类型门限检查两标志任一；
Windows 对 ReFS 直接命中、NTFS 看 `Windows/WINDOWS/Program Files/Program Files (x86)`
任一；Linux 无门限看 `etc/issue`/`boot/vmlinuz` 任一；Android 看 `data/com.android.camera` 快捷标志或
`system/data/misc/app/local` 全部存在。主平台优先取标志文件组与平台复核一致的系统分区，`platforms` 收全部
命中。归档/备份路（tar/zip/7z/AD1/docker/目录检材）对合成根做无类型门限的平台检查，并按包内条目做特征文件
（`huaweicheck.json`、`thunderforensic.json`、`kunlunmobile.json`、`backupinfo.ini`、`backupHistoryInfo.xml`、
`SmartSwitchBackupInf.bk`、`com.tencent.mm.*`、`weixin_resource.zip`、`com.tencent.mobileqq.*`、`info.xml`、
iTunes 清单）与关键词匹配；合成根已判出非手机平台（Linux、DJI 无人机等）时检材就是该系统，`var/backups`、
AOSP 的 `SharedStorageBackup` 这类备份线索不再改判，只记入告警；`.ab`/小米 `.bak` 由保留的原始文件头魔数直接判备份，
独立打开时先建立逻辑文件树，加密备份明确拒绝。手机镜像路（小米固件容器、雷电备份）分区扫描后兜底 Android。

归档/目录检材先在合成根和最多 32 个一级子目录检查 `System/Library/CoreServices/SystemVersion.plist`。
与系统发现共用读取规则，将系统版本文件限制在 64 KiB 以内，解析 XML 或二进制 plist，再按 `ProductName` 区分 Mac 与 iPhone 或 iPad。
命中 `iPhone OS`、`iOS` 或 `iPadOS` 时，自动识别将平台记为 `ios`、厂商记为 `apple`，检材类型为归档，跳过备份关键词匹配。

DJI 无人机由共享的 `identify/dji.rs` 在通用 Linux / Android 标志检查前识别；`os_detect` 与自动识别使用同一规则。每个可读根只检查 `/build.prop` 或 `/system/build.prop`（完整文件至多 64 KiB），要求 `ro.product.manufacturer=DJI`、非空 `dji.build.version`，并且同一根的 `bin/dji_flight` 与 `bin/dji_navigation` 都是文件；冲突属性、目录冒充服务或不完整特征不命中。结论为 `evidence.platform=drone`、厂商 `dji`，OS / 系统发现的 family 为 `dji`；固件版本、设备代号、原始 model、ABI 与 Android 基础版本按属性原值返回，不映射猜测商品型号。私有检材仅通过 `DJI_ORACLE_IMAGE` 和 `just test dji_external_image_detection --lib -- --ignored` 验证，不加入仓库。

回写：有活动案件且检材已登记时，`evidence.platform` ← 平台词（未命中时保持原值）、`evidence.kind` ← `disk` /
`compressfile` / 备份枚举词、`evidence.detection` ← 完整报告 JSON（厂商、显示名、备份特征、告警与逐分区判定），
任务照常结束。

手动指定：`case_evidence_platform_set`（CLI `images platform set <平台|auto>`）把检验人选择的平台写入台账
`setting` 表的 `evidence.platform.<uid>` 键，与审计动作 `evidence.platform` 同一事务提交；`auto` 删除该键，恢复
自动结论。自动识别只写 `evidence.platform` 列，重新识别不覆盖手动选择。读检材时两者一并带出：`EvidenceRef.platform`
是生效的平台（手动优先，其次自动识别），`manual_platform` 是手动选择，案件管理器与镜像信息页据此展示。要求检材已
登记在活动案件中，案件锁定时拒绝；移除检材时一并删除该键。

前端：`src/lib/ipc/autodetect.ts` 包装命令与事件；`useAutoDetect` 模块级缓存按镜像 id 存报告、接完成
事件并刷新活动案件 DTO，失败事件记为该检材的识别错误（取消不算失败）；镜像信息页头部的
`AutoDetectBadge.vue` 只显示结论（平台 / 类型 / 厂商 / 备份）并支持手动重新识别；检材在活动案件中时另有平台选择
（`UiSelect`，`caseEvidencePlatformSet` 写入后刷新活动案件），手动指定时标签显示手动平台，悬停提示保留自动结论。
逐分区判定、标志文件明细、备份特征与告警不在界面展开。
每次识别在右上角「任务中心」的任务页显示为「自动识别平台」（见「右上角任务中心面板」）。

识别限制：macOS 两标志均缺失时不按卷名猜测；部分厂商备份归入 `backup` 大类；
iOS 整盘镜像没有独立判定路径；归档与目录检材的合成根没有文件系统类型，不做 Windows 与 macOS 检查；Btrfs 子卷
（如 `@`）和逻辑检材子目录里的系统不向下探测。这些情况可手动指定平台。复核结论时查看案件回写的
`evidence.detection`（逐分区判定、标志文件、备份特征与告警）。

## 案件数据库

一个案件就是一个目录，布局只在 `core::casework::case_paths` 定义。旧版 `.carve` 案件不迁移、不兼容：打开时
报错要求新建案件，建案时目录里已有旧案件也拒绝。

```text
<案件目录>/
  case.db                    案件台账（core::casework::case_ledger）：档案、检材、卷发布、任务、标签、盘符、
                             读故障、设置与哈希链审计
  case.lock                  进程独占锁（core::casework::case_lock，std::fs::File::try_lock）
  staging/                   构建中的卷索引；打开案件时清空
  evidence/<uid>/            一检材一目录，uid = 检材 image id；移除检材即删除该目录
    facts.db                 文件哈希与类型识别（core::casework::facts_store）
    records.db               插件分析运行与类型化记录（core::analysis::results::record_store）
    analysis.db              旧版本的插件结果，只读（core::analysis::results::legacy_store）
    timeline.db              时间线清单：当前生效的分段文件与上一次构建（core::timeline::timeline_store）
    timeline/segment-<token>.lct
                             时间线分段（列式文件）：文件与变更日志事件一段、每个插件运行一段，发布后不再修改
    search.db                全局搜索任务、命中块清单与尚未并入命中块的摘要（core::search::global_search_store）
    search/hits-<token>.lch  搜索命中块（列式文件），发布后不再修改
    cache/                   可随时删除的缓存
      docker/                Docker 容器来源映射
      zip-backups.zst        ZIP 检材内小米 / Android 备份的展开清单
    volumes/<卷名>/          一卷一目录（part:1 → part-1，过长的卷键截断后接哈希）
      index-<token>.lcx      卷索引（列式文件），发布后不再修改
```

**按写者拆库。** SQLite 在 WAL 下读不等写，冲突只发生在同一个库文件的两个写者之间，所以库按「谁在
写、写多久」划分，而不是按业务领域：

- 台账只放与检材数量或人工操作次数同阶的行，每个写事务都是毫秒级的（登记检材、发布一个卷、改任务
  状态、打标签）；读-改-写一律 `BEGIN IMMEDIATE` 开局取写锁，事务里不做文件 I/O。台账写者之间只有
  短暂排队，忙等上限 10 s 足够。
- 与文件数量同阶、会被逐条增改的数据落在检材目录下的库里，每个库只有一类写者：`facts.db` 由哈希/
  类型识别命令批量 upsert（全局搜索的哈希回填也按批 upsert 进来），`records.db` 由插件运行写（暂存
  运行的记录按批写入，发布与替换各是一个 IMMEDIATE 事务；记录按记录类型存在 `rec_<类型>` 类型化表中，
  结构随结果保存）。不同检材的写入互不排队。旧版本写下的 `analysis.db` 只读，不迁移。
- 成批生成、生成后只读的派生数据不在任何库里：百万行的卷索引、时间线、搜索命中都在内存中排布成列，
  写进 `staging/` 里一个还没有人读的私有文件，完整校验后移入检材目录，再由一个短事务在清单里登记
  （卷索引登记在台账的 `volume` 表，时间线分段登记在 `timeline.db`，命中块登记在 `search.db`），
  发布后只读，被替换的文件在提交后删除。建这些文件再久也不占任何共享库的写锁，期间浏览、搜索、
  时间线照常读旧文件。列式文件的格式在 `src-tauri/vendor/volume-index`（卷索引）与
  `src-tauri/vendor/case-columns`（时间线分段、搜索命中块：同一种带校验的分段容器，查询时只读列）。
  其中的长文本（事件内容、来源键、`extra`、命中上下文）按约 64 KiB 一块用 zstd 压缩：一页只解几块，
  整列的文本筛选把行切成区间分给多个线程，每个线程逐块解压。
- 选库还是选列式文件，看数据怎么被写、怎么被读：逐条合并、点查（摘要、类型）和任意列的筛选排序
  分组（插件记录）留在 SQLite；整体重建或只追加、按时间或序号分页、按列扫描聚合的派生列表（索引、
  时间线、命中）用列式文件。实测（`benchmark_case_stores`，130 万文件的 Win11 卷）：时间线
  419 MB → 36 MB，搜索命中每条 1,112 B → 83 B，摘要与类型每个文件 763 B → 184 B；各查询见下文。
- 读路径（列表、分页、状态查询、导出）从不建库、不跑 DDL、不做无条件写：库不存在就按空结果返回；
  孤儿 `running` 行的修复只短等写锁，等不到就只在本次结果里按中断呈现。

**台账（`core::casework::case_ledger`）。** `application_id = 0x4C434344`（"LCCD"）标识这是 LovelyCarve 台账，
`user_version` 是结构版本，不是当前版本的台账拒绝打开。表：`case_profile`（唯一一行：案件 uid、编号、
名称、检验人、描述、逻辑锁、创建/更新时间）、`setting`（案件级 KV；检验人手动指定的检材平台也存在这里，
键为 `evidence.platform.<uid>`，结构版本因此不变）、`evidence`（`uid` 唯一、
`path_key` 唯一——同一来源在案件里只有一条记录；自动识别的平台、类型与完整报告 JSON）、`volume`
（每个 `(检材, 卷)` 当前生效的索引文件名、遍历开始时间、源卷大小、证据指纹、卷号、条目数、截断；
表保留早期两文件布局的列，发布时两组文件名与时间列写入相同的值，不是这一形态的行不算发布）、
`tag`、`drive_letter`、`read_fault`、`task` / `task_followup`（见「插件任务调度」）与 `journal`。
外键一律 `ON DELETE CASCADE` 到检材：删除检材行即带走它的卷记录、标签、盘符、读故障与任务。
时间戳是 RFC 3339 UTC（毫秒、`Z` 结尾），字典序即时间序。

**审计（`core::casework::case_journal`）。** 建案、开关、改名、锁定、检材增删都与对应的审计记录在同一个台账
事务里提交。每条记录的 `hash = sha256(前一条 hash ‖ 长度前缀的各字段)`，链首是案件 uid；
`case_journal::verify` 重算整条链，篡改或删除中间记录都会断链。案件检材上的任务（`TaskKind::journaled`，
只排除全显列表、媒体物化、二维码与 OCR 等预览辅助，以及文件列表按勾选批量计算、存入检材自身存储的单个文件哈希
与类型识别；单个文件的导出照常记录）由 `app/workflows/task_journal.rs` 记录：取得资源开始运行时记
`task.started`，最后一个登记释放时记 `task.settled`；明细是任务 id、种类、是否自动触发、创建与结束时间、结局以及
任务视图（对象片段、计数、标签与标志）。生命周期事件同步发出，由专用线程排队写入；CLI 退出和桌面端退出在关闭案件前
先写完队列。案件先于任务关闭或进程中断时没有 `task.settled`，该任务在审计链中保持未完成，事后不补写结束时间。

**生命周期（`core::casework::case` / `commands::casework::case`）。** `case_create` 建目录、取进程锁、建台账（文件已存在
时拒绝，绝不覆盖）；默认编号 `LC-YYYYMMDD-xxxxxx`，检验人默认取系统用户名。`case_open` 取进程锁、
校验台账、载入检材与卷记录并自愈（`case_heal.rs`：清空 `staging/`、删除不属于任何检材的检材目录、
删除早期两文件布局的卷记录、删除索引文件缺失或当前版本读不了的卷记录、回收卷目录里记录之外的旧代
文件与没有记录的卷目录；被删记录的卷在检材加载时重新遍历），再记 `case.open`。`case_close` 记审计、checkpoint 台账 WAL、释放连接与锁，再卸载运行态镜像。
`case_lock`/`case_unlock` 翻转逻辑锁：锁定后拒绝改名、添加与移除检材、手动指定平台以及重建与删除卷索引，
完整清单是 `case::LockedEdit`，统一经 `CaseState::ensure_unlocked` 拒绝，错误码 `caseLocked`；台账自身的写入方法
（改名、登记检材、移除检材、指定平台）自行检查，桌面端与 CLI 走同一处。已登记检材的路径刷新、识别结论回写、
缺失卷的首次索引发布不受锁影响；`case_remove` 只删除案件自己的文件
（台账、锁、`evidence/`、`staging/`），目录里的其它内容原样保留，目录空了才删除目录本身；
`case_list` 读应用数据目录下的本地登记簿（`core::casework::case_registry`）并附台账档案；
`case_option_query`/`case_option_save` 读写 `setting` 表。`CaseState` 是台账的读缓存（检材与卷记录）
加上索引文件写不出时留在内存中的索引，台账本身是唯一事实源。登记簿 `case_index.json` 由本机的全部 LovelyCarve
进程共用：修改时独占旁边的 `case_index.lock`，新文件落盘后整个替换旧文件，读取不加锁。读不出的登记簿报错，
不当作空列表；无法解析的在下一次修改时改名为 `case_index.damaged-<时间>.json` 保留。

**检材。** `image_load` 与案件打开时把已加载镜像登记为检材（以 image id 幂等；来源已是另一个检材时
拒绝加载）。首次登记触发自动识别首任务与 `trigger = auto` 的依赖链根任务。移除检材先取消它的全部
未终结任务，再在一个事务里删除检材行（级联）与它的手动平台设置并记 `evidence.remove`，最后在锁外删除整个检材目录；
Windows 上仍被打开的文件删不掉时短暂重试，残留留给下次打开时的自愈。

**卷发布（`core::casework::case_ledger_volumes`）。** 每个卷的遍历结果在 `staging/` 写成一个索引文件并通过完整
校验，发布时移入卷目录，在一个台账事务里登记 `volume` 行（`publish`）；比台账里更旧的遍历不会覆盖更新的
（`Superseded`），被替换的文件在事务提交后删除，删不掉的留给自愈回收。复用：卷记录的源卷大小、证据
指纹、卷号与已加载镜像一致且索引文件在时直接复用，不重走文件系统。索引文件写不出来时（磁盘已满、目录
不可写），索引留在 `CaseState` 的内存中继续回答浏览查询，台账不记录它，任务以「保存索引失败」结束，下次
加载检材时重新遍历；之后同一卷的成功发布取代它。宿主 Docker 容器卷（`core::catalog::host_docker_index`）
走同一条发布路径，来源映射缓存在检材的 `cache/docker/`。LVM 分区的遍历下到其逻辑卷，逻辑卷的文件在分区
索引的子树里；逻辑卷不单独建索引（`walk_volume` 拒绝 `lvm:N:M`），否则同一批文件会在全局搜索与 `find` 中
出现两次。

**检材库（`core::casework::evidence_db`）。** 五个检材库共用一套连接策略：写者（`open_writer`）必要时建检材
目录与库文件，新库在一个 `BEGIN IMMEDIATE` 事务里一次建全结构并盖上各自的 `application_id`
（facts "LCFX"、records "LCRC"、timeline "LCTL"、search "LCSR"；旧版只读的 analysis 库为 "LCAN"）与 `user_version`；读者
（`open_reader`）库不存在时返回 `None`，从不建库；只改已有数据的写者（删除、孤儿修复）用
`open_existing`，忙等上限由调用方给出。版本不符的 `records.db` 拒绝打开，提示移除检材后重新加入以重建；
派生的 `facts.db`、`timeline.db`、`search.db` 版本不符时在案件打开的自愈里删除（连同时间线分段与命中块），
需要时重新计算、重建时间线、重新搜索，清单没有登记的分段与命中块文件同时回收。
哈希、类型识别与插件结果只为案件里的检材落库；未在案件中的镜像结果只留在会话里。

`facts.db` 每个文件一行、只存它自己的部分：摘要按字节存（不是小写十六进制的值保留原文），类型识别只存
分数与文件长度，其余部分（标签、MIME、分组、描述、扩展名）同类文件都一样，在 `type_kind` 里存一次；
没有按 SHA-256 或标签的二级索引（没有查询用到），合并不再逐批全表计数，每批按节点 id 排序写入。
130 万个文件四种摘要加类型识别：原格式 945 MB、写入 186 s，现在 228 MB、17 s；向已有 130 万个文件的库
合并一小批从 227 ms 降到 17 ms。

`records.db` 的记录分页在没有任何筛选时取运行里该类型的记录数（与记录同一事务维护），不再逐页全表计数。排序、
筛选、关键词与列取值统计不用一条 SQL 语句单线程读完所有记录：记录 id 切成若干区间，最多 8 个连接并行
各读自己那一段（`record_scan::RecordScan`，2 万条以上才分开），并只读用到的列；页面先找出这一页的记录 id，
再按 id 读整行。取值统计在 Rust 里按值计数，不用 `GROUP BY`：实测它的临时表在多个连接上并不会更快。含义由
`record_scan/reference_tests.rs` 对照原来的单条语句固定。100 万条记录：首页 226 ms → 2 ms，按时间列排序
1.15 s → 80 ms，列取值统计 0.95 s → 73 ms，关键词筛选 0.58 s → 0.11 s，跳到中间一页 112 ms → 27 ms。

**全局搜索。** 每次搜索是检材 `search.db` 里的一行任务（`global_search_history`），命中是检材
`search/` 下的列式命中块（`case_columns::hits`，`core::search::global_search_store`），在 `global_search_chunk`
按序号登记；CalcHash 与命中文件哈希（`global_search_hash`）算出的来源摘要先按搜索与节点 id 存进
`global_search_digest`，空摘要不覆盖已存的值，搜索或补算结束时并入命中块，翻页不再逐个文件读取。命中块里
属于文件的字段（节点 id、卷、路径、文件名、大小、来源种类、摘要）每个文件只存一次，编码与模式是字典，上下文按块压缩，上下文预览只在它不等于
由上下文推出的预览时才存，不再为大小写不敏感匹配另存小写副本。关键词过滤先看上下文本身有没有可能命中，
只对可能命中的行推导预览，并按行区间在多个线程上进行。任务行在搜索启动时即以 `running` 落库——任务即
历史，删除任务 = 删除整次搜索（含命中块与摘要）；命中带递增 `hit_seq`，表格经 `global_search_hits_page` 服务端
分页（关键词过滤命中预览/文件名/路径/模式的小写形式包含小写关键词；按文件 `node_id` / 按 `md5` / 按
`sha256` 去重，保留每组的第一条，没有摘要的命中留在所在文件的组里；`after_seq` 支持增量轮询），含义与原先的 SQL 一致，由
`global_search_store/reference_tests.rs` 对照原 SQL 固定。运行中的搜索首批命中立即成块、之后至多每秒
写成一个命中块，收尾（`finish`）把一次搜索的命中块与摘要合并为一个，补算哈希结束时再合并一次。默认上限
20 万条命中（4 万个文件）：原表 212 MB、写入 2.4 s，现在 16 MB、0.5 s（合并另需约 0.2 s）；去重分页
0.5–0.9 s → 约 9 ms，关键词分页 0.34 s → 约 25 ms，普通分页约 2 ms（摘要没有并入命中块时约 18 ms）。引擎 `core::search::global_search` 从台账读出检材各卷当前的索引文件，按范围（分区/
标签/树节点或卷内路径）解析可扫对象——分区按卷键选索引，分区索引包含其中的逻辑卷；树节点在所在卷的索引里
定位，目录（含逻辑卷的根）就是索引里它名下的那段子树——可选已删除文件、
未分配空间（`$未分配簇`/`diskgap:` 虚拟节点直读镜像字节）与命中源 MD5/SHA256 回填；关键词走 Aho-Corasick（`core::search::keyword::keyword_search`，编码页可选），
各编码的字节变体在编译时合并进一台自动机（`keyword_literals`），相同字节只保留最高优先级编码的来源。
纯 ASCII 词是「忽略大小写」模式，由自动机的 ASCII 大小写等价表匹配，不复制并折叠扫描缓冲区；非 ASCII
词是「原样」模式，按原样及整词大小写变体精确匹配——自动机带大小写折叠时，原样模式的命中要再核对
一遍字节，避免折叠 GBK 尾字节或 UTF-16 高字节。只有一种模式时命中无需逐条哈希；两种都有时按编码
优先级对区间去重，重叠命中与跨窗口 carry 规则不变。自动机是一台 DFA，有两种结果相同的扫法：四路并行
走表（`keyword_walk`：四台状态机各走窗口的四分之一、同步前进，单核约 2.5 GiB/s，不随模式数量与数据
内容变化）和库的带预筛搜索（候选字节稀少时快几倍，密集时慢几倍），逐窗口按实测耗时取快的。正则走
`core::search::keyword::keyword_regex`（ASCII/UTF-8 字节直扫，GBK/UTF-16 解码文本匹配后映射回字节偏移——GBK 按解码器
实际消耗的字节数逐字符对齐（`core::search::keyword::gbk_units`：单字节 0x80 的「€」、GB18030 四字节字符与各类错误都
不是两字节）；同一编码的全部正则每块只解码一次，并先用从语法树推出的必含字面量在原始字节上预筛，
不可能命中的块跳过解码）。扫描工作池在 `core::search::global_search_scan`：一个计划器线程边解析范围
边把成批的工作单元放进队列（`plan`），worker 同时开扫，不等整卷的文件行读完——进度里的对象总数在
计划完成前（通常是头一两秒）还会增长。每个逻辑核一个 worker，但不全都同时在扫：计算（匹配、解压、
解密）按核数伸缩；在内核里拷贝、等磁盘则不然，页缓存里的小文件读到 8 个 worker 左右不再变快，冷盘上
并发读过多只会把时间耗在内核里。`Throttle` 比较各 worker 报告的工作时间与同期进程的用户态 CPU 时间
（`core::platform::cpu_time`）：前者多出的部分是 worker 在等待（内核拷贝、磁盘、锁、抢不到核）的
时间，据此调节同时扫描的 worker 数，使处于等待的约为 10 个——以读盘为主时十来个 worker 在扫，其余
在批次之间休眠、不占工作；以计算为主（多关键词多编码、正则、读取主要是解压的 E01）时全部在扫。CPU
时间按整个进程计，同一进程里的其他计算会让它多放行一些 worker。每个 worker 复用一个 1 MiB 的扫描
窗口（装得进 L2）：文件系统有就地读取器时
（`FsSession::with_range_reader`：NTFS 含命名流、ext2/3/4、FAT / exFAT、APFS、HFS+、ZFS、连续
镜像区间，文件夹与归档中未压缩的文件），源只打开一次，新字节直接读进窗口里 carry 之后的位置；其余文件系统把数据片经访问器拷进
同一个窗口。命中上下文直接从扫描窗口截取（carry 至少留「前文 + 最长模式」，后文跨窗口时由下一个
窗口补齐），不按命中回读文件。纯关键词搜索（以及不含定位断言的正则）不匹配全零窗口。可随机读的源
≥32 MiB 时切 16 MiB 段；文件系统报得出数据区间时（`FsSession::data_ranges`：NTFS 的稀疏段与未初始化
尾部、ext 的空洞），纯关键词搜索只为数据区间建段——每个 NTFS 卷的 `$BadClus:$Bad` 与卷等长、几乎
全稀疏；不可随机读的源整段扫描（分段后每段都要从文件头跳读，总读量随段数平方增长）。每文件上限按
文件序保留最靠前的命中，整源与分段扫描选出同一批命中。扫描结束时记一行 info 日志，列出各阶段耗时
（扫描总时间、读取、匹配、记录构建，全部 worker 之和，以及同期进程的用户态 CPU 时间；扫描总时间
除以墙钟即平均在扫的 worker 数）。
宿主 Docker 容器文件在范围解析时一次性映射到底层卷上的文件节点，worker 按底层节点读取、命中仍记在容器
节点上；CalcHash 多 worker 并行，回填在单连接上分批提交。按哈希去重前，`global_search_hash`（任务种类
`searchHash`，任务 id `search-hash:<搜索 id>`，同一搜索同时只跑一个）为已结束的搜索补算命中文件中没有 MD5 的
那些（`core::search::global_search::hash_hit_files`；未分配空间与分区间隙不算）：`facts.db` 里已有的 MD5 直接
记为命中来源的摘要，其余多 worker 读一遍，进度按文件数报到 `task-progress`。两条哈希路径共用一个 worker 池
（`global_search/hash.rs`）：每个源的读取在 `collect_read_faults` 里进行，遇到合成补零字节的源不产出摘要；
摘要按批写入 `global_search_digest`（空摘要不覆盖已有值），文件的摘要同时合并进 `facts.db`，写入前核对源检材未变。文件列表在
重新激活时重读可见行的摘要，补出新值的哈希列随之显示。单个文件读不出来计入 `read_errors`
（界面显示「N 个对象读取失败已跳过」）并记 warn 日志，范围内每个读不出的目录也计一次；没有数据流的文件（`fs_dispatch::MissingDataStream`：
`$Secure` 等只有命名流或索引的 NTFS 元文件，以及镜像摄于系统更新中途、只剩 `$FILE_NAME` 的记录）按空
文件处理，不算读取失败，只记 debug 日志。每个检材最多保留 20 个任务，滚动删除；扫描失败同样落 `failed` 终态。重启或收尾落库失败残留的 `running` 行由任务列表查询改判 `failed`
（启动先登记在跑再落行、列表先读行再取存活集，刚启动的搜索不会被误判）。收尾时任务行已被删除
（删除运行中的搜索只等 10 s）的命中一并清掉。命中与哈希回填失败的批次留在缓冲里随下一批整批重试
（`INSERT OR REPLACE` / 按源 UPDATE，幂等），积压超限或收尾仍写不进去时整次搜索以该错误失败，不
静默丢数据：写者缓冲已接收的命中，写块失败时命中留在缓冲里，下一批到来时连同重试（按序号只接收一次）；
摘要回填按来源 upsert（空摘要不覆盖已有值），重试幂等。任务面板运行期间每 2 s 轮询任务列表。

**时间线。** 时间线是检材 `timeline/` 下的列式分段（`case_columns::timeline`，`core::timeline::timeline_store`）：
一个基础分段装各卷索引的文件事件与已加载镜像的 NTFS 变更日志事件，每个有时间点的插件运行另有一段；
`timeline.db` 只是清单（`timeline_segment` 记当前生效的分段、行数与来源水位，`timeline_build` 记上一次
重建的结局、错误与时间）。分段内事件按时间排序（同一秒按到达顺序），事件类别（来源应用、数据类型、
时间角色、来源任务）每种组合存一次，内容按最后一个 `/` 拆成目录字典与文件名，来源键按最后一个 `:`
拆开，`extra` 只为有值的行存，这些文本按块压缩；行 `id` = 分段在清单里的序号 `<< 32 |` 行号。查询把清单里的各段当作一条
时间线读，顺序为（时间、分段、行）：时间范围是二分，分页先按时间在各段上二分定位、再合并一页，桶计数
沿时间顺序扫一遍；桶键与 SQLite `strftime(格式, 秒, 'unixepoch', '+N hours')` 的输出逐字一致（移植了
SQLite 的历法算法，超出其范围的时间没有桶），内容过滤与 SQLite `LIKE` 一致（只对 ASCII 字母忽略大小写），
目录每次查询只匹配一次。这些含义由 `timeline_store/reference_tests.rs` 用原先的 SQL 逐项对照固定（唯一
差别：超出范围的时间不再在桶分页里占一个位置）。130 万文件加 36 万条变更日志的 Win11 卷：原 SQL 投影
419 MB、重建 8–10 s、桶统计与明细分页每次 0.6–2.3 s；分段 36 MB、重建 1.3 s、桶统计约 10 ms、明细
分页约 5 ms、按内容筛选的分页约 26 ms、状态查询约 2 ms。投影规则由代码显式定义：`file` datatype 投影
各卷索引里的文件行（time 角色字段 = Mtime，Ctime/Atime 不进时间线，`tl_flag` = 修改，`from_app` =
卷键），`plugin_event` 投影检材 `records.db` 中已发布运行的时间点（记录里带时区偏移、声明了时间线角色的
时间戳字段；`tid` = run_id，`from_app` = 插件 id，`tl_flag` = 角色，`content` = 记录标题）以及旧案件
`analysis.db` 的插件时间线事件（`tl_flag` = event_type），`ntfs_usn` 投影 NTFS 变更日志；缺时间戳或
时区未知的本地时间跳过。两条投影路径为：`timeline_start` 创建重建任务（`TaskKind::TimelineBuild`），写出
新的基础分段与全部运行分段，在一个清单事务里整体替换（幂等）；失败或取消时什么都不发布，原时间线照常
服务，清单只记下这次的结局。插件运行发布时（`project_published_run`）写出该运行的分段并在同一事务里
去掉被它替换的运行的分段，移除任务时（`remove_run_projection`）去掉该运行的分段——写路径自动投影；
重建期间发布的运行保留自己的分段（重建只替换开始时已有的清单行）。重建结果与 `timeline_status` 的
`unindexed`、`unreadable` 列出没有完整索引的卷与卷索引缺少的目录，其中的文件没有事件；它们每次从当前的索引求出，
不存进清单。`timeline_status`
状态机 `buildRequired`/`running`/`stale`/`ready`：上一次重建没有成功、文件水位（投影规则版本 + 各已索引卷的
「卷键@遍历开始时间」）变了，或清单里投影的运行不等于现有已发布的运行（`records.db` 与旧版 `analysis.db`）
时为过期；查询面 `timeline_count`（strftime 动态时间桶 + 时区参数化 + 桶分页）/
`timeline_datas`（`tl_time desc` 明细分页）/`timeline_types`（`group by from_app,type` 两级维度）/
`timeline_range`/`timeline_export` 都带 `imageId`，共享参数族（start/end/time_zone/time_unit/
from_apps/data_types/pairs/text/show_delete），两级勾选按 `(from_app, type)` 对精确过滤。前端
`TimelinePanel.vue`：状态机确认创建/更新、手绘柱状图点击钻取（范围收窄 + 粒度降档，压栈撤销）、虚拟
明细表（序号/时间/类型/内容/时间类型）、双击文件行经 `fs_node_locate` 跳回文件列表、配置弹窗（当前
检材的应用树两级勾选）与 CSV 导出。mactime body-file 导出模块为 `core::timeline::mactime`（命令
`fs_timeline_export`）。

## 卷索引

每个遍历过的卷有一个只读的列式索引文件（扩展名 `.lcx`）：目录浏览、文件全显、按名查找、全局搜索的
文件清单、时间线的文件事件与离线检材的浏览都从它读取。文件格式、构建器、读者与查询用到的列判定在
`src-tauri/vendor/volume-index`（库名 `volume_index`），它不依赖应用的类型；应用一侧是
`core::catalog::volume_index`，负责 `FsNode` 与索引行的互转、由卷遍历建立索引，并提供其余模块查询索引的
全部函数，catalog 之外的代码不直接打开索引文件。寻址模型在 `core::filesystem::meta_addr`，文件系统数组在
`core::filesystem::fs_all`。界面与 IPC 把「遍历一个卷并建立其索引」这项任务称为卷快照（`snapshot_*`、
`snapshot-build-progress`）。

**文件格式。** 一卷一个不可变文件：64 字节头、若干各自按 8 字节对齐的段和一张段表，一段就是一列（定长
小端元素或原始字节），各段带校验和。行按目录树先序排列，同一目录的子项按「自然序名称，节点 id」排，
所以一棵子树是一段连续的行，子项沿 `subtree_end` 逐个取出，路径由父链还原而不落盘。按节点 id、元数据
地址、名称和「父目录 + 小写名」查找，都是在各自排好序的行序上二分；扩展名有字典与文件计数，每个目录
带子项数、已删除子项数与其下未删除文件数。文件里没有哈希表，建立与查找的耗时不取决于检材里名称的
分布。时间戳按列保存墙上时间和一条拼写规则，不符合规则的原文逐条保留，读回的节点与遍历给出的逐字节
一致。文件内容只由行决定，与行到达的先后无关（共用同一节点 id 的行除外：先到的一行是该 id 解析到的
行）。打开只检查头、段表与各段长度，不读段数据；之后跟随的每个偏移都做边界检查，损坏的文件报错而不
崩溃，`verify` 核对全部校验和与读者依赖的每条约束。读者跳过不认识的段；改变已有段的含义才需要新的
格式版本，自然序是格式的一部分。格式细节见该 crate 的 `README.md`。

**构建。** `volume_index::walk_volume_index` 把卷遍历（`core::catalog::snapshot::volume_snapshot::walk_volume`）
给出的行直接交给构建器，不经过中间文件。遍历经 `RowSink` 逐行推送：NTFS 成批读入 `$MFT`、多线程解析后重建目录树，
APFS、Btrfs、ReFS 各有单遍快路径，其余文件系统逐目录枚举；快路径中途失败时接收端 `restart` 丢弃已收
的行，改由通用遍历从头再来。已删除的目录只记录、不展开。遍历受条目上限
（`DEFAULT_MAX_SNAPSHOT_ENTRIES`）约束，达到上限的索引标记 `truncated`，并记下没有列完的目录。未删除的
目录列不出时遍历继续，索引记下它的节点 id、路径与读取错误：通用遍历逐目录得到（卷的根目录也算），Btrfs 与
ReFS 的快路径遇到错误就退回通用遍历；APFS 快路径把打不开（包括未解锁）或扫描出错的卷记在该卷的根目录上；
NTFS 按 MFT 记录重建目录树，目录自己的记录读不出时，指向它的现存条目在树中没有位置，这个记录只有节点 id、
没有路径。遍历结束后构建器排序并排布各列
（`finish_index`，阶段之间检查取消），`write_verified` 把结果写入一个必须不存在的新文件并刷盘，再重新
打开做一次完整校验；校验失败或写入中断的文件随即删除（`PartialOutput`），已发布的索引原样继续服务。
文件写不出来时 `write_or_keep` 把排布好的索引留在内存中，回答同样的查询。

**提前列目录。** ext 卷（以及只含 ext 逻辑卷的 LVM 分区）的通用遍历由最多 8 个线程提前列出目录
（`volume_snapshot/listing.rs`），已列好而未取走的条目有上限。遍历仍按原来的顺序逐个取目录，行的内容与
先后、条目上限在哪里截断都与线程数无关；列目录时遇到的坏扇区计入遍历所在的操作。正在使用的物理磁盘只用一个
线程。

**寻址模型。** 读取以 `(image, volId, metaAddr, metaAddrHigh)` 四元组寻址（`meta_addr::FileQuery`）。
`fs_all::FsAll` 按分区表顺序枚举文件系统，LVM 容器后紧跟其逻辑卷，无分区表的归档/文件夹证据得到
单个 `root` 条目；多设备文件系统（Btrfs、bcachefs、ZFS、APFS Fusion、跨盘 VMFS）的成员设备不是
独立文件系统，只有打开它的第一个成员分区有条目（`partitions::device_sets` 在检材打开和合成检材
注册时写入 `Partition::member_of`；文件树把其余成员列为 `unsupported:N`，浏览、索引与挂载都拒绝
它们）；`vol_id` 就是数组下标，`part:N` / `lvm:N:M` 卷键与之双向映射，台账的卷记录与索引文件的头
同时保存两者。`meta_addr::classify` 把适配器节点 id 归类：NTFS MFT 记录号、ext4/btrfs inode 是元数据地址
（已删除文件的地址仍然有效）；NTFS 命名流用 `meta_addr_high` 携带流名哈希，btrfs 用它携带子卷 id；
未分配簇、盘隙、FAT 系统结构与 `deleted:run:` 走块级 `(offset, length)` 寻址而不经过元数据地址
（分成多段的删除文件取第一段的偏移与总长度，各段都在节点 id 里，由 `image_runs` 读取）；
FAT/ReFS/APFS 等路径型文件系统 `meta_addr = 0`，靠路径判别。`filedb_resolve_meta_addr` 按
`vol_id` 选出卷索引，由 `volume_index::node_id_for_meta_addr` 以索引为权威把四元组解析回节点 id，再交给
`fs_read*` / `fs_stat` 读内容。

**查询。** 查询函数接收打开的索引（`volume_index::open` 返回 `IndexReader`，即 `Arc<VolumeIndex>`），按职责
分在 `lookup`（目录列表、计数、节点查找）、`directory`（目录页）、`flat`（全显与通用文件查询）与 `scan`
（整份索引的遍历）。它们遵循遍历记录下来的树：

- 目录的子树是挂在它下面的行，名称只差大小写的两个目录互不包含对方的文件；
- 以目录为起点时，关键词与路径条件看到的是相对该目录的路径，与实时遍历一致；
- 子树里有没有文件由每个目录预存的计数给出，与子树大小无关；
- 共用同一节点 id 的行（一个硬链接文件的多个名字）在任何排序中并列，按行序给出。

被遍历覆盖的父节点是列出过的卷根目录与未删除目录；其它 id（未知节点、文件、遍历不展开的已删除目录、
读不出的目录、截断的遍历没有列完的目录）返回 `None`，由命令层改为实时列出，离线检材则报告索引记下的读取
错误。`volume_index::unreadable` 给出一个索引中读不出的目录，可限定在若干目录之下；没有路径的记录可能属于
其中任何一个，范围内总是包括它。`children_page` 按「自然序名称，节点 id」以 keyset 游标分页；`child_counts`
读每个目录的计数，截断的索引把计数标为 `inexact`；`category_summary` 按种类统计。`query_files`
（`filedb_query_files`）支持名称前缀 / 子串 / 通配（`nameGlob` 在小写名上按完整文件名匹配 `*`、`?` 与
字符组）、路径前缀 / 子串、扩展名、种类、大小区间与删除状态；条件在分页之前求值，结果按自然序名称
排序后取 `limit` / `offset`。每个卷分别分页，目录范围由 `pathPrefix` 表示，文件名模式不解释为路径 glob。
`indexed_page` 是带筛选与排序的目录页，结果由 `directory_query::memory_page` 定义（目录优先、所选列、
节点 id），这里只是从列上读出同一页。`visit_rows` 把每一行交给时间线，`visit_files` 给出一次内容搜索
要读的文件（整卷，或 `FileScope` 圈定的目录子树与单个文件），`visit_nodes` 给出每一行的完整节点，供 CLI 的
`index export` 导出。`filedb_volumes` / `filedb_query_files` 由 CLI 的 `volumes` 与 `find` 调用
（`filedb_resolve_meta_addr` 经 `rpc`），`src/lib/ipc/filedb.ts` 保留对应的类型化封装；桌面文件列表经
`fs_children_page` / `fs_flat_page` 读取同一份索引。

**读不出的目录。** 未删除的目录读不出时不能显示为空目录。实时遍历（`FsSession::walk_visit*`）与卷索引都用
`core::filesystem::tree::unreadable::UnreadableDirectories` 给出它们：总数与前 20 个的卷、路径、节点 id 和读取
错误。由遍历或索引得到的结果都带上自己范围内的目录：卷快照的状态与任务（`SnapshotRef`、
`TaskCount::UnreadableDirs`）、文件全显、全局搜索、时间线、mactime 导出与目录统计；目录导出把没能导出的文件与
目录列进 `failures`。插件运行把视图（`HostView`）列不出的目录记为运行告警（`RunContext::warn_unlisted`）。
没有缺少任何目录的结果不带这个字段。CLI 把它们写成 `unreadableDirs`
（`src-tauri/src/cli/unreadable.rs`），并以状态 2 退出。已删除的目录常常列不出，也没有结果声称覆盖它们，不计入。

**没有完整索引的卷。** 全局搜索与时间线只读案件中已发布的卷索引，所以还要给出范围内没有完整索引的卷
（`case_ledger_volumes::unindexed_volumes`，与读不出的目录合为 `IndexGaps`）：应当有索引的卷
（`volume_snapshot::browsable_volume_keys`，即有文件系统且未锁定的分区，或目录与归档检材的 `root`）里，没有发布
索引、索引截断或源卷大小已变的那些。范围只是若干文件时，只有标签指向的文件不在任何索引中才算缺少。搜索历史把
它们存在 `scope_json` 里。没有缺少时结果不带 `unindexed`；CLI 把它写成卷的地址，并以状态 2 退出。

查询的含义由测试固定：`volume-index` 的测试逐行在还原出的节点上求值筛选与排序并对照，应用一侧
（`volume_index/reference_tests.rs`）用随机生成的卷，把索引的回答与 `flat_query` 的谓词和比较器、
`directory_query::memory_page` 以及直接扫描遍历行得到的结果逐项对照。

浏览命令的数据源（`commands::filesystem::filesystem_snapshot_index`）：开着案件时是台账里该检材源卷大小
与已加载镜像一致的卷索引，加上文件写不出而留在内存中的索引（同一个卷两者都有时用内存中的，它是更晚
的一次遍历）；没有案件时是会话索引（遍历结果写在进程临时目录里的同格式文件，随会话释放而删除，写不出
时同样留在内存中）。`fs_children_page`、完整 `fs_children`、`fs_child_counts`、`fs_subtree_empty_dirs` 与
`fs_flat_page` 优先读索引，未覆盖时回退到实时列出。`fs_flat_page` 只使用未截断的索引，并对索引没有下探
的已删除目录拼接实时恢复遍历。删除单卷索引（`snapshot_drop`）删除卷记录、留在内存中的索引与整个卷目录。

**文件全显（deepsearch / allowAllFiles）。** 列表请求与逐级浏览同构，只多
一个布尔——前端叫 `deepsearch`，后端叫 `allowAllFiles`；置位后起点 `parentId` 从「列一层」变成「以该
节点为根递归平铺全部文件（含符号链接，不含目录）」。命令 `fs_flat_page`
（`commands/filesystem/filesystem_flat.rs`）接受 `keyword`（命中名称或路径）、`sort` / `sortdesc`、
`skip` / `limit`（默认 100，上限 5000）与表达式过滤 `filter`（`core::catalog::flat_query::FlatFileFilter`：
名称通配、相对起点的锚定/子串路径、扩展名、类型标签、链接指向、元数据地址、已删除、大小区间与整除、
三个时间列的显示口径区间、类别扩展名集合），一次返回 `{items, total, truncated}`，范围内有目录读不出时另带
`unreadable`。
`volume_index::flat_page` 在起点对应的连续行区间上求值：起点为整卷时是全部行，目录起点是该目录的子树。
筛选只读列——不读路径的条件在区间较大时分多线程判定，读路径的条件沿先序遍历顺带拼出路径，不为每行
爬一次父链；排序键是从列里读出的数（名称、路径与扩展名用预存的名次），只在数值并列处比较文本，取一页
不需要给其余的行排序。只有落在返回页里的行才还原成节点。范围内没有子项的已删除目录随页返回，由命令层
拼接它们的实时恢复遍历。两条数据源（卷索引 → 实时遍历）共用 `flat_query` 的谓词与比较器；多卷起点
（镜像根）与已删除目录的实时拼接行按「每个来源取前 `skip + limit` 行」的窗口经 `FlatPageAssembler` 合并
切页。实时遍历与拼接结果按 `(image, parent)` 缓存在 `AppState::flat_walk_cache`（FIFO 2 条），前端「刷新」
传 `refresh` 作废。`fs_flat_ext_counts` 给出起点子树的扩展名直方图，只供 CLI 使用。全显请求不进入后台任务
队列（实时遍历只在没有索引时发生并被缓存）。前端 `DiskFileList` 以 infinite 模型消费：`useVirtualList` 的 `virtualCount`
按服务端总数撑开滚动条，可视区间越过已加载末尾即按 `skip = 已加载行数` 补页；关键词 / 漏斗 / 排序变化
按请求签名去抖后从第一页重载；搜索框输入即自动进入全显、清空即退出，切走面板或切换镜像自动复位。

## 文件系统会话复用

递归、批量或同一 command 内包含多次文件系统操作的路径应优先使用 `core::filesystem::tree::fs_tree::FsSession`，而不是在
循环里反复调用 `children_for_image` / `file_stat` / `read_file_limited` / `stream_file_chunks`。
`FsSession` 在一次请求内按卷缓存 `fs_dispatch::Volume` 句柄，目录导出、ZIP 导出、目录统计、时间线/
卷遍历、媒体物化、`fs_read`、`fs_preview`、`fs_digest` 和多种原类型预览因此可以复用
同一个 Ext4、Btrfs、ReFS、XFS、UFS、SquashFS、exFAT、APFS 等卷实例。Dokan 只读挂载的路径解析
和目录枚举使用 mount 专用 session listing profile，保持不展开 deleted/unallocated/orphan 取证增强节点，
同时让单次深路径解析复用已打开卷。`SnapshotWalker` 目前保留为
`FsSession` 的兼容别名；新增整树遍历、批量 stream 或 stat+read 组合路径应直接命名为 session，避免把
这个机制误认为只服务卷索引的遍历。交互式 `fs_children` 仍保持按请求打开，后续若需要跨请求热卷缓存，应先
增加明确的内存与生命周期预算。

ext 卷按请求打开时不再读镜像：检材会话按卷保留第一次打开读到的超级块、组描述符（每个块组几十字节）与日志
回放结果（`volumes/ext4/session.rs`），没有正常卸载的卷也只回放一次日志。这些内容里的坏扇区在每次打开时照样
报告。正在使用的物理磁盘内容会变，每次打开都重新读取。

没有正常卸载的 ext 卷，块的原位置可能是较早的版本，最新的在日志里。元数据块经 `ext4-view` 或 `Ext4Volume::read_block`
读取，文件内容的位置由 `data_runs` 给出，两者都已换成日志中的版本；按块号直接读镜像得到的是较早的版本，只用于找回
删除项（`volumes/ext4/replay.rs`）。

## 分页 IPC

大规模目录、Journal 和案件派生数据不应新增全量返回接口。新增分页接口统一使用
`Page<T>` 形态：`items`、`nextCursor`、可选 `total` 和 `truncated`。游标应基于稳定排序键，而不是裸
offset。当前普通目录已提供 `fs_children_page`，优先由卷索引返回单页，
索引未覆盖时回退到实时列出；
文件列表通过 `fs_children_page` 的可选 `query` 参数发送元数据过滤和排序，采用目录优先、排序键、节点 ID 的稳定游标；索引只还原当页的节点，实时来源在后端过滤排序。
「隐藏空目录」也随 `query.hideEmptyDirs` 交给后端，从当页和总数中一起去掉整棵子树没有文件的子目录：索引路径读每个子目录预存的
「其下未删除文件数」，为零的即排除，不遍历子树；实时路径沿用 `fs_subtree_empty_dirs` 的判定，索引能判定的由索引判定。
已删除目录、Docker 容器根和任何来源都判定不了的目录保留显示，镜像根层不过滤。
未传 `query` 的兼容调用仍按 `(name,id)` 分页。哈希/标签等派生列和路径筛选通过有界分页取得完整目录后沿用客户端语义；普通滚动按需补页，定位目标会补齐到目标页。
目录计数只对可见行查询，未索引目录通过 `pageSize:1` 获取总数，不再传输其完整子列表。没有索引的实时来源仍可能需要枚举整目录以计数和排序。NTFS USN Journal
提供 `fs_usn_journal_page`，ext4 jbd2 历史 block revisions 提供 `fs_ext4_journal_blocks_page`。旧
`fs_children`、`fs_usn_journal` 和 `fs_ext4_journal` 仅作为兼容入口保留，新的 UI 或
批量调用应优先使用分页接口。案件派生数据虽然仍保留 `fs_digest_load`、`fs_ftype_load`、`fs_tags_load`
全量兼容入口，但新调用方应优先使用 `*_load_nodes` 按当前节点集合水合，避免一次目录切换拉取整镜像
摘要、类型识别或大型标签表；标签编辑应优先使用 `fs_tags_apply_changes` 增量写入，不应为了清除一个
标签而提交不完整的整镜像标签 map。

后端事件：

- `task-entry`
- `task-lifecycle`
- `task-progress`
- `image-load-progress`
- `raid-detect-progress`（阶段与当前阶段的对象计数，总量未知时为 null；不是全程百分比）
- `image-hash-progress`
- `image-export-progress`
- `fs-export-dir-progress`
- `bitlocker-scan-progress`
- `snapshot-build-progress`
- `autodetect-finished` / `autodetect-failed`
- `global-search-progress`
- `timeline-progress`
- `carve-scan-progress`
- `qr-scan-progress`
- `evidence-link-received`（只发给主窗口，无负载；链接留在队列中，由 `plugin:evidence-links|take` 取走）

事件订阅必须通过 `src/lib/ipc/events.ts` 或领域 wrapper。

## 时间线

- 重建同时投影卷索引中文件的修改时间、插件事件，以及已加载镜像各 NTFS 卷的 `$Extend\$UsnJrnl:$J`；USN 以独立类型 `3`（NTFS 变更日志）参与筛选、热力图、分页与导出。日志读取不依赖文件目录索引，因此目录索引未完成也可生成日志时间线。旧源水位升级为 `usn-v1:` 前缀，已有成功结果会提示重建一次。
- `volumes/ntfs_journal.rs` 复用现有 VMDK/NTFS 只读数据源，按数据运行列表跳过稀疏前缀；连接属性走原 NTFS 流式读取路径。固定大小缓冲区处理分块和页间零填充，时间线不再受日志面板的 64 MiB 上限限制。取消在每个数据块检查，已投影批次保留并标为取消；读取失败向任务中心传播。
- `ntfs-core`（Apache-2.0）负责 V2/V3 二进制记录解析，本地适配层验证记录边界、保留 FILETIME 原始精度并拒绝缺失时间。V4 仅含区间信息、没有时间戳，不伪造时间线事件。原始解析结果保存在时间线 `extra` JSON 中，行时间仍为 Unix 秒。
- USN 行使用卷键与 USN 唯一标识历史事件，保留事件文件名、MFT 与父目录编号；不把可能复用的 MFT 编号直接跳转为现存文件，不声称重建了完整历史路径。删除日志是有效事件，默认“排除已删除文件”筛选不会隐藏该事件；该筛选继续作用于卷索引中已删除的文件行。

- 默认显示当前检材的事件，顶部保留内容搜索、检材/类型筛选、已删除开关与重置；未创建时提供创建入口，新数据通过内联提示更新。
- 年度热力图使用 `timelineCount` 按显示时区、所选年份的完整起止区间聚合（最多 366 个日桶），与明细分页无关；缺失日期补零，强度相对该年单日峰值分为四档。默认年份取当前检材最新事件年份，支持切换年份。
- 热力图遵循检材、类型、内容和删除状态筛选，保留全年背景；点击一天替换当前时间选择，明细及导出限定到当天。图表年份切换仅改变概览，明细的有效时间范围始终显示在列表上方。
- 趋势视图保留年到秒的粒度与逐层返回，钻取区间与已有选择相交，避免切换到粗粒度后意外放大范围；可收起概览以增加列表空间。
- 事件列表以单行显示完整时间、事件类型、内容、来源与定位入口；单击在右侧详情栏展开完整摘要和来源标识，双击文件或点击定位回到文件列表。所有导出沿用已应用的查询条件。

## 文件恢复与雕刻

全局搜索、时间线、文件恢复和分析结果的初始页共用 `WorkspaceStartState.vue`：居中显示图标、标题与主按钮，读取失败时附上原因，历史记录或刷新放在左上角插槽。加载期间禁用主按钮；时间线创建前隐藏筛选、空表格和计数，读取失败可在初始页重试，开始构建后进入工作区。

全局搜索和文件恢复通过 `analysis-workspace.css` 共用记录侧栏、工具栏、筛选条、状态条与新建弹窗样式；选中记录的详情由 `DetailDock` 展开，搜索在表格下方、文件恢复在右侧（正文使用共享 `FileDetailLayout` 模板，与时间线事件详情共用）。初次读取已有记录或出现新记录时自动展开侧栏，普通进度刷新保留用户手动收起状态。恢复页通过 `carve_scan_list` 列出当前检材在本进程中保留的会话（沿用最近三个会话的回收策略，活动扫描不会回收），切换记录时隔离迟到的结果请求；`carve_scan_remove` 仅删除当前检材已结束扫描的内存记录，不删除已恢复文件，也不清除任务中心的执行历史。重启应用后不会保留这些内存记录。

一次扫描是一个 `CarveScanSession`，按 `phase` 依次运行两个可选阶段：`filesystems` 选中任一文件系统族时先做文件系统恢复（见下文），`signatures` 为真时再做签名雕刻。两个阶段共用任务 ID、取消令牌、资源许可与暂停状态（`carve_session::wait_while_paused`）；快照的 `filesystem` 摘要报告阶段进度、卷/目录/文件数、截断与读取故障，阶段失败时记录错误，后面仍有雕刻阶段则继续，否则整个会话失败。扫描范围由 `carve_start` 的 `scope` 解析为字节区域（整盘、分区、分区间隙或 `range` 指定的扇区段），文件系统阶段使用其中的整扇区（`carve_filesystem::sector_ranges`）。

“新建扫描”弹窗先选择恢复方式（文件系统恢复与签名雕刻两张选择卡，文件系统族与“现存文件”开关跟在其后），签名雕刻再选择按类别分组的文件类型，扫描范围与高级上限默认折叠；Esc / 取消保留原有结果。运行时显示阶段进度、暂停/继续和取消。结果区按文件列表组织：`RecoveryTreeRail` 目录树、`RecoveryBrowser` 地址栏与 `RecoveryFileTable` 虚拟表格（沿用 `data-table.css`、`FileNodeIcon` 与已删除行样式）。纯模型 `recoveryTree` 把文件系统结果按卷和记录 ID 建树，签名结果按格式分组为“签名恢复”下的文件夹，行对象按需生成；`useRecoveryBrowser` 持有当前目录、筛选、勾选与目录树展开状态，筛选作用于当前目录的全部后代文件。雕刻结果由 `useCarveResults` 按 `sequence` 游标连续读完，文件系统结果在阶段结束后经 `carve_filesystem_results` 一次读取。勾选键带来源前缀（`f:` 文件系统候选、`a:` 雕刻结果），未勾选时“恢复全部”作用于整个会话。

`core::carving::carver` 以 4 MiB 为读取窗口、以 512 字节为扫描块，仅在块首检查注册格式的
签名。签名命中后由 `carver_format_*` 模块中的对应结构解析器计算文件长度；解析失败的候选只增加签名
计数，不进入结果集。当前注册顺序为 MP3、WAV、AU、WMA、JPEG、PNG、BMP、GIF、PCX、
TIFF、ZIP、RAR、PDF、SQLite。扫描器按签名首字节索引候选格式。
识别出的文件只在本窗口内跳过其占用的块，下一个窗口总是从窗口边界重新扫描：头部声明的长度（BMP、
WAV、SQLite 等）即使有误，也最多让扫描漏看当前窗口剩余部分，不会跳过整段证据。

窗口彼此独立，`core::carving::carver_scan` 因此把窗口按顺序分给工作线程（默认最多 8 个），在调用线程按窗口
顺序合并：序号、进度、签名计数与结果上限的截断位置都与单线程扫描逐字节一致。工作线程最多领先合并
点几十个窗口，观察者阻塞（暂停）时随之停下；某窗口读取失败要等合并到该窗口才上报，之前窗口的结果照常
输出。EWF、VMDK、VHD(X) 与 PMFX 都可并发读取；这几类检材的工作线程仍经
`DiskImage::concurrent_reader` 各自重开一份句柄，各用自己的块缓存与解码缓存。

解析器通过 `carver_reader::CarveReader` 读取：候选位置到当前窗口末尾的字节直接取自扫描缓冲区；跨出
窗口后由每个工作线程复用的预读缓冲区供数，顺序读取时预读量从 64 KiB 倍增到 1 MiB，跳到别处（ZIP
成员头、PDF 交叉引用偏移）则从 4 KiB 重新开始。标记搜索用 `memchr::memmem`，PNG 校验用
`flate2::Crc`，JPEG 熵编码数据按 `0xFF` 批量跳过。结构解析的关键行为如下：

- PDF：结束标记须是前面紧跟 `startxref <偏移>` 的 `%%EOF`（跳过流或注释中的裸 `%%EOF`，无
  `startxref` 的畸形文件退回第一个标记）；大小为最后一个结束标记加其换行的绝对位置。
  只有标记后（跳过补白与注释行）紧接对象头或 `xref` 时才继续寻找增量更新或
  线性化文件主体，且新标记的 `startxref` 必须指向本文件内的交叉引用段，不再盲目向后搜索 16 MiB 并把
  相邻文件并进来。
- ZIP：从第一个中央目录记录逐条走到结束记录，支持 ZIP64 结束记录与定位符、APK 签名块和
  `PK00` 分卷标记。数据描述符优先按记录的
  压缩长度校验（支持 ZIP64 与无签名描述符），搜索止于数据之后的第一个记录，不会越过成员扫到单文件
  上限。中央目录条目多于已走过的本地条目时，说明起点是更大归档内部的某个成员，不作为结果。按成员识别
  DOCX / XLSX / PPTX、ODT / ODS / ODP / ODG、EPUB、APK、JAR、WHL。
- TIFF：长度为各 IFD、离线标签值、条带 / 瓦片和内嵌 JPEG 所及的最远字节，跟随 IFD 链与
  EXIF / GPS / 子 IFD。IFD 表必须完整且字段类型合法；越过区域末尾或
  超过图像尺寸所能容纳的引用（损坏或恶意文件）被忽略而不是采信。
- WAV：支持 RIFF / RIFX / RF64 与 16 字节以上的 `fmt` 块；`data` 之后的块能走到容器声明的长度时取
  容器长度（含奇数长度的填充字节与 LIST 等尾随块）。
- 读取计数精确到当前位置，回退读取位置时同步减少计数，避免 RAR 和跨块 ZIP 结束记录的长度误差。
- 任何格式报告的长度都不超过区域末尾与单文件上限。

扫描运行在统一后台任务和顺序 I/O 资源通道中。`CarveScanSession` 保存签名数、有效结果、稳定序号与
暂停状态；前端通过 `carve-scan-progress` 增量同步，以 `sequence` 游标分页。恢复按
`f{绝对块号}.{扩展名}` 命名，流式计算 SHA-256 并输出 DFXML。代码版权与许可证见
[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md)。

`probe_carve` 示例可导出全部结果（`--dump`）并指定线程数（`--threads`）；镜像带有完好的 ext4 文件系统
时，`probe_carve_truth` 列出每个文件的首个物理偏移与大小，二者按偏移对照即可统计各格式的召回率与长度
准确率。

### 文件系统恢复阶段

`core/filesystem/recovery` 负责只读的 FAT/NTFS/exFAT 引导发现、卷目录或 MFT 枚举和逻辑流恢复。`discovery` 在每个扫描扇区段内报告起始扇区落在段内的已知分区，并按扇区查找引导扇区与残留 `$MFT`；遗失卷使用独立的 `Partition` 几何传入既有读取器，不修改源镜像的分区 ID 或分区表。候选身份由扫描和卷索引限定，结果以 `Arc<RecoveryScan>` 挂在会话的 `FilesystemPhase` 上，随会话回收或卸载检材时的 `purge_image_scans` 一并释放。阶段在 `collect_read_faults` 范围内运行，`RecoveryScan.read_faults` 记录本阶段的坏区。

引导扫描阶段按字节、目录/MFT 阶段按条目报告 `task-progress` 与快照进度。扫描错误和目录读取失败保留在卷结果中，达到卷/候选/深度/节点上限标记截断。FAT/exFAT 恢复枚举使用严格的删除元数据入口，普通浏览沿用容错入口。

恢复工作流还按 NTFS 选项扫描残留 `$MFT`。`volumes/ntfs/recovery` 用分配字节数/完整 run 数推导簇大小，用首 run LCN 和物理记录位置推导卷基址，并验证 `$MFTMirr`、根目录与 USA fixup。BootstrapReader 仅在 `Ntfs::new` 初始化时提供推导的 boot；随后所有数据（含 `$Boot`）来自真实来源。`RecoveryVolume.reconstruction` 明确记录推导过程和来源位置，不改变原镜像的分区表。

`recovery/recycle` 用经过边界验证的回收站 `$I` v1/v2 内容配对同父目录 `$R` 项，恢复原名和路径；`source_node/source_path` 保留未投影的节点。父目录无法按当前身份确认时建立独立的虚拟目录，避免把不同时代的同名删除目录合并。

`carve_recover` 在同一任务中先恢复所选雕刻结果（直接写入目标目录并生成 DFXML），再按 `file_ids` 恢复文件系统候选。候选编号必须属于该会话的文件系统结果且具有可读映射，否则在登记任务前拒绝；不能传入任意原始数据映射。文件系统输出写入新建的 `recovery-<UUID>` 子目录，`recovery/layout` 按浏览树的规则还原目录：每卷一个 `v<卷号>-<卷标>` 文件夹，目录身份先按记录、缺少父记录时才按路径补齐，环和过深的父链挂到卷文件夹下；每个组件经 `sanitize_export_component` 处理，同一文件夹内忽略大小写去重并加 `-n` 后缀。输出采用独占创建，逐块检查取消和逻辑长度，并在失败时先关闭再移除未完成文件及其留空的文件夹。报告为 JSONL，逐文件记录来源、原路径、相对输出路径、SHA-256、错误和操作范围的 `ReadFaultReport`。完整读取成功不能证明删除文件未被覆盖。

## SQLite 预览与删除记录恢复

SQLite 原类型预览的 schema/sample 与分页请求均通过 `core::preview::sqlite::sqlite_preview_budget` 限制 SQL
执行：每次请求共享 5 秒 / 5,000 万条虚拟机指令预算，每 1,000 条指令检查一次。超限中断并
明确报错，计数失败不会伪装为空表。请求以 `Arc<SqliteSession>` 保持 VFS 文件有效，SQL 执行
移出 `AppState::sqlite_session` 缓存锁；切换数据库或卸载镜像释放缓存引用后，最后一个读取者
结束时清理对应 VFS 文件。

预览把库导入进程内存 VFS（`core/preview/sqlite/sqlite_vfs.rs`）。该 VFS 没有共享内存方法，连接以排他锁模式
打开，wal-index 放在堆内存（VFS 的锁是空操作，预览连接之间不会互相阻塞），并关闭「关闭时检查点」。
同目录的 `-wal` 一并导入，由 SQLite 自己校验并回放已提交的帧，加密库的 WAL 同样适用；表头为 WAL
模式而没有 `-wal` 的库也能打开。`-shm` 用不到；`-journal` 不导入，因为热日志会让只读打开失败，
删除记录视图会单独读取它。sidecar 在前端传入的父目录节点下查找，所以 `ntfs:`、`ext4:`、
`folder:` 这类不含路径的节点 ID 也能找到。CLI 的 SQL 查询根据已解析的路径或节点补齐父目录。

`fs_sqlite_query` 在同一 VFS 会话上执行单条只读 SQL，保留执行预算，并用 SQLite authorizer 拒绝
写入、`ATTACH`、`PRAGMA` 和有副作用的函数。主库截断或 WAL 无法完整导入时，查询明确失败。
结果逐页读取，无需再执行一次总数统计。来源封装保留解析后的数据库节点及查询条件，64 位整数以字符串传输。

`core/preview/sqlite/sqlite_recovery.rs` 接入 vendored `sqlite-core`（`src-tauri/vendor/sqlite-core`，来自
SecurityRonin/sqlite-forensic），为 SQLite 浏览器的「已删除记录」提供 `fs_sqlite_deleted_records`。
与表格预览不同，它不经过 SQLite，而是直接解析库文件的字节：

- 雕刻空闲链表页、页内空闲区、空闲块残留（单元头被覆盖时按列结构重建，rowid 随之丢失）与溢出链。
- 同目录有 `-wal` 时叠加已提交的帧，并雕刻未检查点的帧；没有 `-wal` 而有 `-journal` 时，用回滚
  日志里的事务前页面与当前库比对，得到最后一个事务删除的行和修改前的行。
- 从空闲区恢复被删除或替换的 `sqlite_master` 行，即已删除的表结构。

每条记录带来源、页与偏移、rowid、置信度和表归属：页仍属于某张表的 B 树为「确定」；在空闲页上、
行结构只与一张现存表吻合为「推断」；与多张吻合为「多表匹配」；其余为未归属。现存的行不会出现
在结果里。加密库用浏览器解锁时的同一密钥按页重新解密（自动识别 SQLCipher 1–4 的默认参数，也可
使用表单里的兼容参数），因为逻辑导出会丢掉存放证据的空闲页。加密库的 `-wal` 帧与 `-journal` 页记录
用同一组密钥解密后照常参与：`sqlite-core` 把 SQLite 按密文计算的校验和换成明文页上的校验和，加密文件中
校验和不成立的帧或记录在明文里同样不成立；从第一个无法认证的页面起不再解密，结果里附说明。库超过
512 MiB 时不扫描；结果最多返回 20,000 条，其余计入 `omitted`。
前端 `SqliteDeletedRecords.vue` 按表和来源筛选并本地分页，选中现存表时按其列名显示；回滚日志中
修改前的版本会标出与当前值不同的单元格。

## 命令行与桌面只读挂载

独立命令行入口为 `src-tauri/src/bin/lovelycarve-cli.rs`，用法见 [`CLI.md`](CLI.md)。
CLI 构建不启用 `desktop` 特性，不链接 Tauri、WebView 或 GUI 工具包；Windows 的 `asInvoker` 清单由构建脚本在链接时嵌入。

**命令树。** `cli/cmd.rs` 与 `cli/cmd/*.rs` 用 clap derive 定义整棵命令树：检材内的读取用 `ls`、`cat`、`stat`、
`find`、`grep` 等熟悉的动词，其余为「名词 动词」。每条命令都是可序列化的类型化值，同一个值从命令行解析、
在 batch 中解析、发送给案件后台进程并在那里执行。`cmd::meta_of` 为每条命令登记输出类型（JSON / 字节）、
能否与其他查询并发、删除确认、使结果不完整的字段、查找结果为空时的 `notFound`，以及只在进程存活期间有意义的
命令（`unlock`、`raid assemble`、`carve start`、`vss open`、`mount`，一次性运行时以 `needsBackend` 拒绝）。
命令直接调用 `commands::*` 的函数（传 `host::State` 等宿主类型），与桌面端 IPC 走同一份实现；`schema`、帮助、
补全和代理技能的命令参考都由这棵命令树生成。地址（`/<别名>/<卷>/<路径>`、`/<别名>/@<节点 ID>`）由
`cli/types.rs` 解析，`cli/workspace.rs` 维护别名（案件检材的别名保存在案件设置 `cli.alias.<规范化路径的哈希>`，
所有进程看到同一个地址），`cli/browsing.rs` 与 `cli/navigation.rs` 用索引分页驱动
`core::filesystem::tree::path_resolution`（与 Python 读取库共用的名称匹配与符号链接规则），把地址解析为从检材根到节点的位置，
`cli/msys.rs` 还原 Git Bash / MSYS2 改写的地址。

**rpc。** 构建脚本 `build/cli_rpc.rs` 读取 `lib.rs` 的 `generate_handler!` 注册表与各命令的真实函数签名，生成
按 IPC 参数名调用任意已注册命令的 `cli_rpc_dispatch.rs`，以及 `rpc --list` 的参数清单 `cli_rpc_operations.json`。
新注册的后端命令因此自动可以经 `rpc` 调用；需要更合适的命令行写法时再在命令树中增加专门命令。命令签名中
出现不支持的注入参数时构建失败。

**一次执行。** `cli/runtime.rs` 解析参数后，无需后端的命令（`schema`、`system`、`completion`）直接回答，
`--dry-run` 只打印解析结果，密码按 `@文件`、标准输入或终端提问读取，再确定案件目录（`-C`、
`LOVELYCARVE_CASE`、所在目录）。案件有后台进程时把命令交给它；否则在 16 MiB 栈的专用线程上启动 tokio
运行时（工作线程与阻塞线程使用同样的栈），创建 `AppState` 并调用 `app::setup::initialize`，由 `cli/exec.rs`
执行：校验时区、拒绝 `needsBackend` 命令、确认删除、显示进度。退出前等待本进程的后台任务，取消任务、
关闭案件、停止插件并释放媒体缓存。`shell`（`cli/shell.rs`）与 `batch`（`cli/batch.rs`：argv 请求、`$ref`
引用、只读查询并发与屏障、原始字节的十六进制响应和 `output` 保存）在一个进程中连续执行。

**案件后台进程。** `cli/backend/` 实现 `case open` / `case close`：`case open` 以隐藏的 `case serve <目录>` 启动
子进程，它持有该案件目录的文件锁（`registry.rs`，记录按 `evidence_path_key` 规范化的目录分组，位于用户数据
目录的 `cli-backends/`），只监听回环地址并以随机凭据认证（`server.rs` / `client.rs` / `protocol.rs`）。请求携带
解析后的命令值；只读查询经读写门并发执行，其余命令独占。JSON 结果按长度帧传输，原始字节以至多 8 MiB 的块
流式传输并以成功或错误帧结束，进度事件在同一连接中按帧转发。持锁即拥有：锁能被取得说明后台进程已退出，
客户端清除残留记录并报告 `caseBackendExited`，不凭 PID 判断，也不自动重启。每个连接由自己的任务应答，
监听循环只接受连接：`case close` 在读写门上排队时后台进程照常应答，之后到达的请求以 `caseBackendClosing`
拒绝，轮到 `case close` 时仍在排队的请求同样被拒绝，随后取消其余任务、关闭案件后退出。读取请求和写出结果
都在阻塞线程上进行，停止读取的客户端不会占住运行时的工作线程。桌面状态不参与这条链路。
客户端发出请求后不再写入，服务端为每个请求起一个线程读这条连接：读到结束或重置即视为客户端已离开，
请求不再排队；执行中的命令先取消它经 `Exec::task_id` 取得 ID 的任务（`RequestTasks`），查询随即被丢弃，其他命令再有至多 2 秒完成或收尾，以免改动只做了一半，仍未结束的
（如 `tasks wait`）随后被丢弃，读写门随即释放。转发命令的客户端（一次性命令、`shell`、`batch`）安装
Ctrl+C / Ctrl+Break 处理：关闭打开的连接（共享而不复制套接字：Windows 上刚连接的套接字的副本可能自认为未连接），
等交换返回、命令报告 `cancelled` 后以 130 退出，此后不再发起新请求。进度按请求转发（`progress.rs`）：
事件按其中的任务 ID 交给启动该任务的请求（`RequestTasks`，`Exec::load` 打开检材的任务也在其中）；
不含任务 ID 或任务不属于任何运行中请求的事件只交给独占运行的请求，同时运行的查询收不到。带进度的请求由
自己的线程写出进度帧，事件在 256 条的有界队列中等待，客户端读取跟不上时丢弃更新的事件；一次写入的超时为 60 秒。

**输出。** 各命令的 `render` 与 `cli/render.rs` 生成文本；`--json` 时 `cli/output.rs` 输出 JSON（`cli::Json`
保存后端序列化的文本，保留字段顺序，需要时才解析），字节结果以 `{"encoding":"hex","data"}` 表示，
`cli/projection.rs` 实现 `--json=fields`，`cli/incomplete.rs` 按 `meta_of` 的字段判断结果是否完整（退出码 2）。
`cli/jq.rs` 在 CLI 解析参数时编译 `--jq`，并去掉会自定退出码或写标准错误的内置函数（`halt`、`debug`、`stderr` 等）。
一次性命令在输出端运行表达式，输入是本地或案件后台返回的 JSON，可先选取 `--json=fields` 指定的字段。本进程执行的命令
在单独的线程上求值，运行时仍能处理 Ctrl+C。完整性判断使用原始命令结果。
`cli/progress.rs` 把后端的实际阶段与计数映射为 stderr 的进度行、OSC 9;4 进度和 `--events` 的 JSONL；`Monitor`
以 RAII 管理刷新线程及 OSC 状态。`cli/background.rs` 跟随任务中心的 `task-entry` 事件：命令返回后仍在运行的
任务、命令成功而它启动的任务却失败，以及 `automatic` 任务算作后台工作；`tasks wait`、一次性命令和 shell／batch
退出前的等待以及 `case close` 报告它们的结局，失败或没有报告结果即以 `tasksFailed` 失败。后端命令的错误带上
IPC 名称，渲染为「后端错误」块。可执行文件旁的 `plugins/` 同样参与插件发现，`lc-plugin-host` 也从可执行文件旁查找。

代理技能 `skills/lovelycarve-cli` 随 CLI 安装包发布：`SKILL.md` 与 `references/workflows.md` 手写，
`cli/skill_tests.rs` 用命令树解析其中的命令行和 batch 请求；`references/commands.md` 由同一测试模块从命令树渲染，
`just update-cli-skill` 运行其中被忽略的写入测试重新生成，文件与命令树不一致时测试失败。

`cli/navigation_tests.rs` 用合成镜像验证 RAID → LVM → Btrfs 导航、按成员限定的 RAID 检测、NTFS 大小写回退与
重名卷；`just test-cli` 以真实进程验证读取器夹具、容器与加密卷、batch、shell、案件、后台进程（跨进程复用、
解锁与组装、隔离、认证、关闭与崩溃恢复、中断客户端后取消请求、等待独占命令时关闭）、输出与事件、时区、读故障以及无窗口启动和中断退出码。

桌面只读挂载由 `app/workflows/mount.rs` 编排，`commands/system/mount.rs` 提供命令，
`core/platform/dokan_mount/` 负责 Windows Dokan 投影。挂载使用 evidence session，
范围读取复用文件系统适配器；共享、句柄和挂载点在卸载证据及关闭应用时清理。
主程序与 CLI 不链接 `dokan2.dll`：随附的 `vendor/dokan-rust` 在首次使用时按 MemProcFS 的方式加载它，
先找 Dokany 安装在 System32 中的库（与驱动同一次安装），再找程序目录和测试 / example 程序上一级的
Cargo profile 目录，只解析一次、不卸载；`dokan_mount::require_library` 在挂载前确认库可加载、驱动应答，
否则以 `ffiUnavailable` 报告缺少库或驱动。x64 与 ARM64 共用这条路径，未装 Dokany 时程序照常启动。
`fs_mount_supported` 只表示平台是否提供挂载（Windows），前端据此隐藏其他平台的挂载入口。
CLI 的 `mount` / `umount` 调用同一组命令（取消共享经 `rpc`），后台进程退出时释放挂载与共享。

## 界面与交互

本章记录主窗口各页面的交互约定与组件归属；视觉与交互规范见 [前端规范](FRONTEND.md)，状态归属与资源收尾见 [前端模块与生命周期](FRONTEND_STRUCTURE.md)。

### 文件列表与可拆分预览

- 文件列表默认展示名称、类型、大小、修改时间；删除状态、标签（标签列隐藏时）和递归列出时的所在子目录直接标记在名称旁。完整路径、哈希及其他取证字段通过「显示列」开启，已有列偏好保留。
- 顶部地址栏（`FileListToolbar.vue`）放目录树开关、上一级、面包屑、刷新、搜索与预览开关。表格上方的筛选条（`FileFilterBar.vue`）左侧是列表范围（当前目录 / 所有子目录，即逐级浏览与文件全显）与生效条件标签（`model/filterChips.ts`），右侧是导出与显示列；目录树标题条、筛选条与预览标题条同高。表头漏斗平时隐藏，指针进入表头时显示，有条件的列常亮。页脚只放条目数、勾选统计、结果完整性与卷快照状态。
- 每个收窄列表的条件（列条件、关键词、隐藏空目录）都让空结果显示为「没有符合条件的条目」：服务端按条件返回空页时已加载条目也是 0，不能只看已加载数。条件由后端执行时页脚总数标为「符合条件」；目录读取失败在表格区域显示原因与重试。
- 右侧预览默认关闭，单击文件或点击「右侧预览」按钮时打开；目录树可收起并保留展开状态。搜索范围为当前目录及子目录，筛选条的导出作用于勾选的文件或目录，未勾选时作用于光标行；其他取证操作在右键菜单。
- 左键单击整行（含名称）只移动光标，双击或 Enter 打开；Ctrl+单击 / Shift+单击经 `useFileSelection` 的 `toggleChecked` / `checkRange` 勾选，不弹出预览；鼠标侧键「后退」返回上级。右键菜单都建在共享的 `UiContextMenu` 上：行（`DiskRowContextMenu`）、表格空白处（`FileListBackgroundMenu`）、表头（`FileColumnMenu`），目录树有自己的菜单。行菜单的作用对象由 `useFileRowMenu` 在打开时定下（`scope`）：右键的是勾选行时为全部可见勾选行，否则只有这一行，`useFileActions` 的复制、导出、哈希、识别与打标都按它取目标。
- 选中目录后主动打开「右侧预览」会显示该目录并允许拆分；预览已经打开或拆分时，点击目录行同步目录属性。预览关闭时，单击目录仍只选中，不自动展开预览。
- 打开右侧预览时主窗口保持当前大小，预览在窗口内分配宽度（见「详情栏与固定窗口大小」）。预览左边缘可拖动调整宽度（支持方向键）并记住宽度，拖动只在窗口内与列表分配宽度。窄窗口以右侧浮层展示，关闭即可继续浏览。
- 拖动预览标题栏超过 48px 后松开，或点击拆分按钮，打开独立 Tauri 窗口；只有创建成功才收起停靠栏。独立窗口接管该列表的预览，随后点击文件、从目录树打开文件或从搜索结果定位时都在同一窗口切换，主界面不再展开停靠栏；切换检材后明确打开的新文件也会同步。工具栏按钮在拆分后用于聚焦独立窗口。
- `lib/ipc/previewDock.ts` 的选择事件携带 owner / preview 标识、递增 revision，以及文件节点、检材、完整路径、识别结果、哈希和字节定位目标。窗口先订阅再请求最新选择，避免开窗期间的切换丢失；接收端忽略迟到的旧 revision。不同 owner / preview 的窗口互不跟随。
- 独立窗口「停靠到右侧」通过 `lib/ipc/previewDock.ts` 请求原列表，携带 owner / preview / request 标识。原列表保存最新同步的节点与完整路径，确认当前检材仍匹配后恢复预览并切回文件面板；窗口收到确认后才关闭。原列表关闭、切换检材但尚未选择新文件或通信超时时保留独立窗口并提示原因。直接关闭独立窗口会结束拆分模式，主预览保持关闭，下一次打开文件恢复内嵌预览。
- `usePreviewDock` 管理窗口归属、拆分状态和订阅生命周期；识别类型、哈希与主题继续使用原有跨窗口同步。拆分与收回会重新挂载内容，视图标签、滚动位置和搜索条件不随窗口迁移。

### 详情栏与固定窗口大小

时间线事件与文件恢复结果的详情在右侧展开，由 `<UiTransition kind="dock">` 包裹；全局搜索命中与分析结果记录的详情在表格下方展开（`DetailDock` 的 `placement="bottom"`，由 `<UiTransition kind="collapse">` 包裹），页脚留在页面最底部。搜索、时间线、雕刻与分析共用 `DetailDock.vue`（标题栏、可拖动的宽度或高度，右侧共用 `lovelycarve-detail-width`，下方共用 `lovelycarve-detail-height`）。文件列表的详细信息页（含独立窗口）及上述结果详情统一使用 `FileDetailLayout.vue`（完整名称、状态、操作区）、`FileDetailSection.vue`（分组与可选折叠）和 `FileDetailFields.vue`（标签/值、长内容换行、复制反馈）。常用信息默认展开，技术标识默认折叠；可用正文宽度达到 640px 时分组可并列，下方详情达到 960px 时分三栏，哈希、上下文等宽分组仍占整行，下方详情里的宽分组把字段分栏排列。`analysis-detail.css` 仅承载上下文、源文件链接与复核提示样式。

- 主窗口大小和位置由用户控制。切换页面（含 KeepAlive 激活/停用）、打开/关闭详情、卸载详情组件都不调用原生窗口缩放或移动接口。
- 详情在当前窗口内展开/收起：右侧详情足够宽时与表格并列，窄区域以右侧浮层展示；下方详情与表格分高度，表格至少保留 120px，展开后把选中行滚回可见范围。拖动详情分隔条只调整面板宽度或高度并记住选择。
- 首次挂载或切回缓存页面时保留详情的选中记录与面板宽度。各页面详情开合状态不同，也不改变主窗口尺寸；动画关闭时立即完成布局切换。
- `lib/ipc/windows.ts` 只负责独立预览窗口的创建与主窗口聚焦；详情生命周期不管理主窗口几何尺寸。
- 独立预览经桌面专用的内联 Tauri 插件 `preview-window` 创建，适配器位于 `host/preview_window.rs`，在 `lib.rs` 注册并由 capability 授权；只接受预览标签与本地预览页面，不进入取证命令注册表或 CLI。Windows 在 UI 线程复用主窗口的 WebView2 environment，保持原有同源存储与跨窗口同步，原生创建请求按应用串行执行。前端合并同一标签的在途请求，创建前订阅销毁事件，失败时释放订阅。预览窗口可通过标题栏图钉切换原生置顶状态，不持久化到其他窗口。

### `lovelycarve://` 链接

- 案件链接在 `core::casework::evidence_link` 定义：`EvidenceLink` 由案件 uid 和 `LinkTarget`（案件、检材根、节点 ID 加可选字节范围、卷根加卷内路径）组成，`Display` 写出链接，`parse` 校验方案、动作、参数组合、长度和整数范围（偏移与长度不超过 JavaScript 安全整数）。案件链接只含案件内的 ID，不含主机路径；`case_link` 命令为当前案件生成链接并要求检材已登记，桌面的「复制链接」与 CLI 的 `case link` 都经它生成。
- 方案注册用 `tauri-plugin-deep-link`：安装包与应用包按 `tauri.conf.json` 的 `plugins.deep-link` 声明；Windows 与 Linux 启动时若注册不指向当前程序则为当前用户注册（便携版、开发版）。macOS 的打开事件经插件的 `on_open_url` 送达。
- Windows 与 Linux 把链接作为唯一参数启动新进程。`lib::run` 在建立 Tauri 应用前调用 `host::evidence_links::handed_over`：`host::link_relay` 读取用户数据目录 `desktop-links/` 中运行中桌面进程的记录（端口、随机凭据、进程 ID，旁边是进程持有的锁文件；能取得锁的记录已过期并被删除），先把链接交给打开着该案件的进程，再交给没有打开案件的进程，都不接收时本进程照常启动并自己打开链接。解析失败的链接交给任意运行中的进程报告。接收方只在应答送达后入队，发送方因此不会重复打开；发送前调用 `AllowSetForegroundWindow` 允许接收方窗口来到前台。桌面进程因此可以同时运行多个（每个打开一个案件），没有使用单实例插件。
- 接收方把链接放进内联插件 `evidence-links` 的队列（最多 16 条），向主窗口发出 `evidence-link-received` 并把主窗口带到前台。前端 `app/workflows/useEvidenceLinks.ts` 先订阅再取队列。对于案件链接，找到本机登记的案件（另一案件已打开时确认切换），按最近案件的流程恢复检材，再交给回源定位（`useResultNavigation`），在文件列表中选中节点、打开预览并用 `detailFocus` 高亮字节范围。
- 插件安装链接由 `host::plugin_install_link` 解析，仅含插件 ID 和语义化版本。运行中支持该动作的进程可接收链接，无需切换案件。设置中心打开「插件市场」，通过 `plugin_market_download` 从官方索引获取并检视当前平台的插件包，再走插件市场的确认安装流程。

### 界面动画

标题栏的「设置中心」默认进入「界面」页，另有「插件」「日志」「关于」；界面页集中提供浅色／深色主题、动画与挂载偏好。
「设置 → 界面 → 界面动画」提供跟随系统（默认）／开启／关闭三档，
均通过 `useUiPreferences` 的 `motionPreference` 持久化（沿用 `lovelycarve-ui-animations` 键，旧版布尔值
`false` 读作关闭、`true` 读作跟随系统）。快捷开关按最少强制原则切换：打开时只有在系统要求减少动态效果时才写入「开启」。
`main.ts` 在所有窗口挂载前初始化 `useUiMotion`，把偏好与系统 `prefers-reduced-motion` 合并为根元素
`data-motion="full" | "reduced"`，并监听系统变化和同源窗口的 storage 事件。`data-motion` 是唯一开关：
CSS 不再直接查询 `prefers-reduced-motion`，因此「开启」可以覆盖系统设置。

- 关闭（`reduced`）：立即结束正在执行的交互动画并恢复最终布局，`base.css` 把其余过渡和动画统一缩短为瞬时；
  `.spin` 加载反馈继续以半速旋转，不定进度条改为静态满条。
- 开启（`full`）：`motion.css` 中的装饰性动效全部挂在 `:root[data-motion='full']` 下，关闭时根本不运行。
  关键帧只声明起始状态、使用独立的 `translate` / `scale` / `rotate` 属性和 `backwards` 填充，
  与组件自身的 `transform` 叠加且结束后不残留。时长与曲线来自 `--motion-fast|normal|slow` 与
  `--ease-out|in|spring` token（入场用较长时长和减速曲线，退场用较短时长和加速曲线）。

动效分布：弹窗背景淡入、对话框自下方弹性放大，关闭更快；`ui-menu` 菜单与气泡由锚点弹出；
通知从右侧弹入，关闭时固定原位淡出滑走，其余通知平滑归位；工作区与任务面板标签切换对已有容器做上浮淡入，
不重新创建 KeepAlive 面板，文件预览随选中项切换只做轻微透明度过渡；按钮按下轻缩，选项卡片悬停上浮；
空态图标弹出、提示条下滑；欢迎页依次入场并保留插图的轻微循环动画；镜像信息卡片依次入场、磁盘布局逐段生长；
时间线柱状图从左到右生长；子类栏展开与收起使用横向宽度过渡，标签页入场、任务数变化时跳动。
`ui-stagger` 只用于短小、非虚拟化的列表与卡片网格，不逐行动画文件列表、搜索结果等虚拟列表。
切换主题时，`setTheme(theme, from)` 在 view transition 中把新主题从所点控件处圆形展开（不支持时直接切换）。

`UiTransition` 负责条件面板的纵向展开、横向展开、淡入淡出与气泡弹出（`pop`），覆盖搜索筛选、目录栏、结果详情和时间线图表等区域。
`v-disclosure-motion` 统一处理原生 details 的展开/收起，保留 summary 键盘操作与嵌套折叠；`v-content-motion` 默认做轻量淡入，
`.rise` 修饰符用于页面与标签切换，均保留已挂载组件状态。
两者使用 `animateUi` 管理 Web Animations，按 token 取时长与曲线，连续切换、组件卸载或禁用动画时清理临时尺寸和溢出样式。
绝对定位的 details 菜单使用淡入而不裁切其内容。

### 全局搜索界面

- 搜索记录默认收起，点击工具栏「搜索记录」展开；列表保留运行状态、命中数量和时间，窄窗口以侧面浮层显示。无记录时从空状态直接新建搜索。
- 新建搜索默认只展开关键词输入；范围（分区、标签、目录）与高级选项（正则、编码、删除文件、未分配空间、哈希、大小写及命中上限）通过折叠区配置，收起时仍显示当前范围和关键选项摘要。
- 结果表采用文件、路径/来源、命中内容和定位四列，移除每行重复的关键词、编码与普通文件来源标签；未分配空间等特殊来源仍就地标注。单击查看底部完整上下文、模式、来源、偏移、编码、大小与可用哈希，双击或点击「定位」进入文件列表。
- 内容筛选与去重设置默认收起，点击「筛选」展开；已应用条件在收起后仍显示摘要。应用按钮与 Enter 使用相同的服务端筛选逻辑，清除按钮恢复未过滤结果（保留去重方式）。导出继续沿用已应用的筛选与去重条件；运行状态下仍显示进度、取消入口和不完整/读取失败提示。

### 案件管理窗口

`CaseManagerModal.vue` 使用紧凑单列布局，顶部显示案件名称和编号，中间优先展示检材；
`CaseEvidenceRow.vue` 统一普通镜像和 RAID 检材行，直接提供打开操作，路径、添加时间和移除操作按需展开。
RAID 成员、当前检材卷快照和案件详情默认折叠，切换与锁定案件固定在底部。
添加检材复用主壳已有的添加流程，分析统一从右上角「任务中心」面板进入；案件锁定时禁用添加、移除和快照构建，保留只读打开。

### 分析结果目录与记录表

`AppShell.vue` 将 `AnalysisResultsNav.vue` 放入 `SidebarNav` 的中间栏插槽；显示分析大类时替代静态子页面菜单，包括收起状态下的悬停预览。
`SidebarNav` 使用左侧大类栏与中间子类栏，选中大类由主壳的当前页面推导；镜像、工具、分析分别组织页面。BCP 运行显示在该检材的分析目录。
主窗口没有全局底部状态栏；主题切换集中在设置中心的「界面」，当前会话日志在「日志」中搜索、筛选、复制和清空，软件版本与本地构建时间位于「关于」。通用版本读取和控制台捕获由 `src/composables/useAppVersion.ts` 与 `useConsoleCapture.ts` 提供；日志在启动时捕获，即使设置未打开也持续收集，最多保留 5,000 条。
分析中间栏直接显示插件执行结果，不重复大类标题或「分析结果」菜单；目录保留自身搜索框，大类栏底部只有子类栏展开 / 收起，不提供过滤或添加检材入口。收起子类栏后点击分析大类或展开按钮即可重新展开。目录仅显示当前检材，省略重复的检材层级，
以目标为小节标题（`sectionAnalysisGroups`），每节按分类分组（`buildAnalysisGroups`）列出记录类型及记录数：组标题是插件图标与分类名，带告警数与「旧版」徽标，可单独折叠；记录类型挂在中性树形缩进线上，记录数是右对齐的等宽数字，没有记录的类型退为次要色；只有告警的运行也列出。运行概览从结果项工具栏的「运行信息」打开。概览、任务中心等处改变选中项时，目录展开所在分组并只滚动目录自身。目录支持搜索记录类型、分析器与目标。
悬停或聚焦大类会显示对应子类，展开时在原中间栏预览，收起时浮出；离开导航或按 Esc 恢复当前页面的大类，并关闭收起状态的浮层。
悬停不切换当前页面，点击子页面后通过主壳导航并结束预览。
结果目录独立初始化当前检材与结果树，因此从其他页面悬停分析大类也能查看插件结果，点击结果再激活分析页。
`AnalysisResultsPanel.vue` 使用主工作区显示表格；默认选中当前检材首个有数据的记录类型，搜索、排序与 CSV 导出共用同一条件。表格列默认是插件未标 `hidden` 的字段；`useAnalysisColumns` 把用户的显示列选择按插件与记录类型存在本机（`lovelycarve-analysis-columns`，只存与声明不同的选择，用户没选过的字段，包括插件新增的，按声明显示），只影响表格与「复制整条记录」，CSV 仍导出全部字段。来源不占列，由记录右键菜单与详情提供。列按字段类型格式化（大小、时长、布尔、枚举名、列表），偏移、哈希、地址与时间用等宽字体，分析器给出的严重程度以徽标显示在名称前。时间戳按 RFC 3339 显示日期、时间、原始精度与时区（`Z` 与零偏移写 UTC，其余写 `UTC+08:00` 这样的偏移，未记录时区的不补），缺失值退为次要色；CSV 仍导出原始值。
点击记录在当前窗口内打开右侧详情，保持窗口大小与位置；区域较窄时，详情浮在表格右侧；先列字段的完整值（含只在详情显示的字段），再列每个来源文件及其位置说明，技术标识折叠。详情标题栏可切换本页的上一条 / 下一条记录，表格行可用上下方向键移动，详情打开时随之切换；关闭详情时焦点回到打开它的控件，切换过记录时回到最后查看的记录。选中运行时主区域显示运行概览（`AnalysisRunOverview.vue`）。
两者共享 `useAnalysisResults`，使用请求序号隔离快速切换产生的过期响应；案件切换清空旧状态，记录加载失败支持原地重试。
后台完成订阅由独立 effect scope 持有，不依赖目录组件的挂载周期。

### 搜索与时间线回源定位

记录带所属检材的 `imageId` 与来源列表（卷键 + 卷内路径、节点、可选字节范围与位置说明）；文件级运行的结果树节点另带输入文件节点 `sourceNodeId`。分页与详情采用同一查询口径，检材归属以运行记录为准。

分析结果右键「定位源文件」与详情源文件列表同样通过 `useResultNavigation` 激活记录所属检材。来源的卷键 + 卷内路径优先于节点；旧版结果读取 `source.root` + `source.path`（多来源使用 `source.paths`）与 `source.node` 属性，兼容旧 Linuxinfo 的 `linux.root` / 路径型 `linux.source`，缺少时回到运行的输入文件。`fs_source_locate` 在镜像目录中按组件解析并返回导航帧，不需要卷索引；严格保留卷和名称大小写，支持分区、LVM 和 Docker 容器视图，跟随中间目录链接，保留末级链接作为定位目标。越过卷根、循环链接、缺失卷和文件明确报错；缺少来源地址的记录禁用入口。源文件定位不强制打开字节偏移，详情提供多个源文件的独立入口。

全局搜索发出包含检材 ID、节点 ID、命中偏移和长度的 `FileLocationTarget`；时间线文件事件使用记录自身的 `eid` 和 `oid`，不强制打开偏移 0。`useResultNavigation` 先激活来源检材，再等待相同检材的文件列表挂载；案件、检材或页面改变后放弃在途跳转，避免定位到另一份检材。
文件列表通过 `fs_node_locate` 解析祖先目录：普通节点从卷索引读取父链和目标卷标识，分区/根节点不要求存在于索引中，到达该边界后合成导航帧；目标行缺失时明确报错。随后退出全显并清除原筛选，等待目录装载完成后选中、滚动并打开目标。源文件缺失或索引过期时显示可操作的失败提示。插件时间线事件仍展开详情，不把插件事件 ID 当作文件节点 ID。
搜索定位使用 `FileRangePreview`，通过现有 `fs_read_range` 每次读取至多 4 KiB，显示绝对偏移并高亮命中字节；可前后分段浏览并回到命中位置，不受普通预览的 1 MiB 上限限制。独立预览及停靠返回保留原命中位置。越界、短读和过期响应不会被显示为定位成功。

### 右上角任务中心面板

主窗口 `AppShell.vue` 通过 `Titlebar` 的插槽提供「任务中心」入口，活动任务数持续显示在入口上；面板本身是 `TaskHub.vue`。
面板固定在右上角，「任务」与「快速分析」以页签切换（左右方向键可切换），始终跟随顶部当前检材标签，检材名称以只读标签显示在页签行右侧。
页内不提供检材选择器或“全部检材”选项；没有当前检材时显示打开提示，不自动回退到案件第一份检材。
切换顶部标签时任务列表、通知、活动数量和快速分析目标一起更新，其他检材已启动的后台任务继续运行。
任务中心不占用侧边栏或主工作区，案件管理的检材行也不重复放置分析入口。
面板收起时保留组件和选择状态，后台任务继续运行；切换案件时卸载面板并重置目标。

任务页（`TaskCenterPanel.vue`）按状态分为「进行中」（运行、排队、待派发、暂停）、「需要处理」（失败、离线）和「已结束」（成功、取消）三张卡片，沿用镜像信息页的卡片样式：`ui-card` 标题行为主色图标、标题与 `ui-count` 计数，右侧按钮可折叠该段；卡片内每个任务一行，行间细分隔线，状态由所在分组与行内状态徽标表达。同一批次的多条任务折叠为一行（插件名、目标、「已结束 N / M」与进度条，状态取批次中最需要关注的一条），展开后在同一分隔线上缩进列出各任务。「已结束」超过 6 条时其余折叠为「显示其余 N 项」，搜索时显示全部匹配；调度器最近通知收在末尾一张默认折叠的卡片中。分组、排序与状态色（`TASK_STATUS_TONE`）在 `features/tasks/model/taskCenterView.ts`，条目的标题、对象、状态说明、进度与结果页在 `model/taskEntryView.ts`。
任务行第一行是名称和状态徽标（`ui-badge` 按状态色着色，运行中显示进度百分比，成功不显示徽标），第二行是摘要和已用时间（插件提供时加剩余时间）、创建时间或开始时间；只有运行和暂停显示进度条，不定进度显示「处理中」；失败任务的摘要显示错误。
每行右侧只放一个带文字的直接操作（`ui-btn sm`）：文件恢复扫描运行中暂停、已暂停继续；插件任务离线或旧版暂停时「开始」（从头重新分析）；排队或运行中取消；失败或取消后重新分析；成功后改为结果跳转：插件任务在产生分析结果后「查看分析结果」（打开分析结果页并定位该功能的结果，见 `focusAnalysisResult`），全局搜索、时间线、文件恢复（及其恢复文件导出）打开各自页面，Docker 与文件系统加载打开文件列表，平台识别、加密卷解锁与镜像哈希打开镜像信息页。内置任务在详情中始终提供前往所在页面的入口。可用的操作以条目的 `actions` 为准。
点击任务行展开详情：完整错误（`ui-alert`）、对象、文件或系统、选项、开始（未开始则创建）时间、耗时、未完成时保留的进度、结果计数（记录、时间点、告警、读不出的源字节；字段行与采集记录同样式），以及靠右的取消、重新分析、前往结果和靠左的删除；技术标识（任务、检材、系统与运行 ID）再单独折叠。成功不显示进度，失败和取消保留最后进度，不伪装成已完成。重新分析和删除继续使用原确认流程。
内部任务默认隐藏，有内部任务时工具栏显示「内部 N」开关；搜索匹配当前检材的任务名、文件名与系统名。插件任务名按插件语言包翻译。
条目时间统一为 Unix 毫秒（插件任务行的 RFC 3339 时间由后端换算，旧任务行不带时区的 `YYYY-MM-DD HH:MM:SS` 按 UTC），列表时间按本地时区显示（当天只显示时分），插件任务与内置任务按同一时钟排序。
快速分析（`QuickAnalysisPanel.vue`）按插件勾选：同一插件适用于所选系统的系统级功能与全部检材级功能合为一个格子，勾选即运行它们（每个目标一批任务），分析器声明了选项时先在底栏上方填写（未改动的沿用默认值）；文件级功能需要目标文件，只能从文件列表右键提交，这里不列出。工具栏放系统选择（识别出多个系统时为下拉框，单一系统时只读显示，识别中、识别失败可重试、未识别出系统时分别提示）与搜索（插件名、插件 id 或任一功能名），其下一行是覆盖全部列出插件（搜索时为匹配项）的三态「全选」框与「全部展开 / 收起」。插件按收藏、分类（基本信息、系统记录、浏览器、应用程序、日志、数据库、文件分析……，插件自带的分类取其语言包中的名称）、耗时任务分组，分类标题行带自己的三态全选框、已选 / 总数并可折叠，滚动时停在顶部；插件以格子平铺，面板宽 440px 时每行两个，选中格子为浅底加主题色文字，收藏星标悬停时出现。格子右侧的图标是该插件在所选目标上最近任务的汇总状态（执行中、排队、暂停、离线、失败、取消、完成），悬停提示列出插件包含的功能和各自最近任务；任一功能的作业尚未结束时整块不能勾选，已勾选的插件因其他入口开始任务时自动取消勾选。底栏显示已选插件数和其中已有结果、成功后将被替换的插件数，「更多操作」中可重新分析全部任务；提交成功后自动切到任务页。
提交捕获发起时的检材 ID，批量部分失败时保留未完整提交的插件；切换检材会卸载旧组件并停止继续发起批量操作，已经启动的任务仍在原检材下执行。
任务列表来自后端的统一列表：`useTaskEntries` 是模块级单例，按 `task_list` 拉取全部任务、按 `task-entry` 事件增量合并（刷新期间到达的事件优先于较旧的列表）、把调度通知转成 toast，切换案件时清空并重拉；`useUnifiedTaskCenter` 按当前检材过滤（打开检材的任务不属于任何检材，总会显示）并给出标题栏计数，把操作分派给 `task_cancel`、文件恢复的 `carve_scan_pause` / `carve_scan_resume` 与插件任务命令；插件任务命令的回复按与后端相同的映射（`pluginTaskEntry`）先行合并，随后的事件再覆盖。快速分析保持使用插件调度接口。

内置任务的状态全部来自后端登记：命令在登记上写入对象、阶段、计数与结局，前端只按种类格式化（`builtinMessage`），不从领域事件或命令返回值推断结局；关闭面板、切换页面不影响跟踪，执行记录按上述列出方式保留。取消请求先于任务登记发出时（例如检材刚开始加载），任务一出现就再取消一次。

镜像信息页的卷卡入口和锁定加密分区行打开同一个 `EncryptedVolumeUnlockDialog`：格式与区域由纯模型 `model/encryptedUnlock.ts` 给出（检测到签名的分区只配它自己的格式，VeraCrypt 只列扇区整数倍的区域），各格式的凭据在同一表单中填写，统一提交。BitLocker 的内存扫描由 `useBitlockerMemoryScan` 按分区登记，扫描结果保留在卷卡会话中。所有格式的解锁由 `useEncryptedVolumeUnlocks` 持有会话任务，提交后立即关闭凭据弹窗，分区行据其登记显示「解锁中」。
任务中心显示「加密卷解锁」、加密方案与源分区（后端写入的方案与卷键）、排队/运行状态与不定进度，按任务 ID 取消，
结局与解锁所用的算法由解锁命令报告。桌面使用 `sourcePartition` 目标，`EvidenceSession`
持有按原分区 ID 绑定的原生解密文件系统视图；源 `DiskImage` 的字节、几何、哈希与 RAW 导出不变。
目录、文件、范围读取、挂载和卷遍历按节点分区路由到解密视图，节点 ID 与索引仍归属原检材。
成功后后台自动补建该分区的案件索引或无案件会话索引。主窗口仅更新原镜像元数据，
不打开新标签；停用的标签恢复时使用最新元数据。卸载原镜像撤销解密读取；切案后忽略迟到的 UI 结果。
从分区行进入时不提供分区选择，凭据弹窗不显示说明文字。密码只传入 IPC，不进入任务记录。
任务列表也接受当前已加载的会话镜像，未打开案件或镜像没有案件台账条目时仍可查看、取消后台任务；快速分析仍要求选择案件检材。

文件恢复扫描的条目就是它的会话：会话每次变化（发出 `carve-scan-progress` 时）同时发出 `task-entry`，条目 id 是会话的任务 id，另带会话 id 供暂停 / 继续（`carve_scan_pause` / `carve_scan_resume`）；会话保存阶段（文件系统记录 / 签名雕刻）、进度、发现文件数、结束时间与错误。雕刻会话仅存于后端内存（每份检材保留最近三个），不承诺重启后恢复。
搜索和时间线通过 `task_cancel` 取消，取消请求期间列为「取消中」直到任务停下；不提供引擎尚不支持的暂停或重启按钮。Docker 按检材和容器去重，首次展开、进入容器或路径查询触发合并及索引落盘：`fs_docker_prepare` 的 build 模式登记为 `dockerPrepare` 任务，列出容器名、条目数与索引是否保存；目录树和列表的并发读取等待同一次准备（`files/composables/containerReads.ts`），合并不能取消，跨重启的缓存读取也不新增任务。
每个卷的索引构建是一条「文件系统加载」条目：`snapshot-build-progress` 的各阶段同时写入登记——`started/walking` 为读取目录（阶段 `filesystem` 与已读条目数），`indexing` 为排布并写出索引（阶段 `index`），`done` 才报告成功，`error` / `cancelled` 报告失败或取消；复用已发布的索引时标为复用。检材加入案件触发的构建标为自动，手动重建为手动。不估算未知总量，普通文件夹展开不单独制造任务。
案件构建（`app::workflows::snapshot::case_snapshot`）与无案件会话构建（`snapshot_session`）发出同一组阶段，各自报告真实终态：案件中索引文件写不出时任务以错误结束，索引留在内存中供浏览，不算发布成功；无案件会话没有要发布的文件，留在内存中的索引同样算成功。
自动识别平台以 `autoDetect` 任务列出（id `autodetect:<image id>`，每份检材一条，保留最近一次识别）：识别结束时把平台、厂商显示名、检材类型与是否备份写入登记并报告结局；检材加入案件时的首任务标为自动触发，镜像信息页的识别为手动，两者同时进行时共用一份登记。成功摘要为平台与检材类型，结果入口打开镜像信息页；运行中可取消，取消不算失败。镜像信息页把进行中的识别视为识别中，不再重复发起。
重新打开案件时，每份检材保留的搜索（最多 20 次，见「全局搜索」）与最近一次时间线构建由 `task_list` 从搜索历史与时间线状态列出；时间线重建更新该检材的同一条目，哈希、导出、Docker 合并等记录只在本次会话保留。搜索记录删除和重新执行仍从全局搜索页操作，时间线重新构建仍从时间线页操作。

### 前端职责入口

业务面板按生命周期、查询、操作和显示拆分，后续新增代码优先进入已有职责 owner：

| 文件 | 建议方向 |
| --- | --- |
| `src/features/files/components/DiskFileList.vue` | 列表装配与公开定位契约；查询、筛选、选择、键盘、菜单、预览、导出、派生写入分属 composable，工具栏/表格/底栏/浮层独立 |
| `src/features/preview/components/DiskFileDetail.vue` | 预览装配与按需 viewer；前缀/解码/识别、媒体租约、搜索、hex、拖拽各自持有资源 |
| `src/features/search/components/SearchResultsPanel.vue` | 配置、历史/进度、分页、执行和导出分离，36px 结果表由子组件拥有 |
| `src/features/timeline/components/TimelinePanel.vue` | 构建、聚合、筛选、记录分页和导出分离 |
| `src/features/carving/components/CarvePanel.vue` | 配置、历史/任务、雕刻结果游标、文件系统结果、浏览树、预览与恢复分离 |
| `src/features/files/components/DiskFileTree.vue` / `src/features/preview/components/viewers/ZipViewer.vue` | 树加载/元数据/纯投影、归档/成员读取/虚拟树各自拥有实例生命周期 |

拆分时保持现有行为和 IPC 契约不变，先加边界和测试，再移动逻辑。

## 功能与 IPC 对照

下表按工作流列出前端入口与后端命令域；完整注册表以 `src-tauri/src/lib.rs` 为准，组件只调用 `src/lib/ipc/` 的类型封装。

| 功能 | 前端入口 | 主要命令 / 事件 |
| --- | --- | --- |
| 案件与证据 | 主壳、案件管理、文件会话、文件列表「作为检材打开」 | `case_*`、`image_load`、`image_nested_path`、`image_unload`、`physical_disks_list`、`image-load-progress` |
| 镜像信息 | 分区、校验、识别与 RAID | `image_info`、`autodetect_evidence`、`case_evidence_platform_set`（手动指定平台）、`raid_*`、`image_list`（手动重组选择成员）、`autodetect-finished` / `autodetect-failed`、`raid-detect-progress` |
| 文件浏览与预览 | 文件列表、详情、独立预览窗 | `fs_children*`、`fs_flat_*`、`fs_subtree_empty_dirs`、`fs_docker_prepare`、`win_drive_letters`、`fs_read*`、`fs_media_*`、`fs_preview*`、原类型预览命令 |
| 索引与快照 | 卷快照、全显和文件查询 | `snapshot_*`、`fs_child_counts`、`snapshot-build-progress`；目录与全显经 `fs_children_page` / `fs_flat_page` 读取卷索引 |
| 标签与派生数据 | 文件列表的标签、哈希与类型列 | `fs_tags_*`、`fs_digest_load_nodes` / `fs_digest_persist`、`fs_identify_type`、`fs_ftype_load_nodes` / `fs_ftype_persist` |
| 校验与导出 | 哈希、导出任务 | `image_hash_compute`、`image_export_raw`、`fs_digest`、`fs_export*`、`image-hash-progress`、`image-export-progress`、`fs-export-dir-progress` |
| 数据浏览 | 数据库预览与 BCP 分析结果导入 | `fs_sqlite*`、`fs_realm*`、`bcp_import` |
| 回源定位 | 搜索、时间线与分析结果的定位 | `fs_node_locate`、`fs_source_locate` |
| 链接 | 右键「复制链接」、主壳接收 `lovelycarve://` | `case_link`；桌面专用的 `plugin:evidence-links\|take`、`evidence-link-received` |
| 全局搜索 | `SearchResultsPanel.vue` | `global_search_*`（按哈希去重的 `global_search_hash` 以 `task-progress` 报进度）、`global-search-progress` |
| 时间线 | `TimelinePanel.vue` | `timeline_*`、`timeline-progress` |
| 文件恢复 | `CarvePanel.vue` | `carve_*`（含 `carve_filesystem_results`）、`carve-scan-progress`、`task-progress` |
| 加密与历史卷 | 解锁弹窗、卷影副本 | `encrypted_volume_unlock`、`bitlocker_scan_memory`、`filevault_inspect`、`shadow_copy_*`、`bitlocker-scan-progress` |
| iOS 本地备份 | 镜像信息页的解锁与异常检查 | `ios_backup_unlock`、`ios_backup_audit`，操作与边界见 [iOS 备份](IOS_BACKUPS.md) |
| 挂载 | 卷挂载与共享控件 | `fs_mount_supported`、`fs_mount_readonly`、`fs_unmount_readonly`、`fs_mounts`、`fs_share_mount` / `fs_unshare_mount`、挂载点命令 |
| QR/OCR | 文件详情 | `qr_scan`、`ocr_scan`、`qr-scan-progress`，可用性由构建特性决定 |
| 插件与任务 | 设置、任务中心、结果面板 | `plugin_*`、`sched_*`、`analysis_*` |
| 任务中心 | 任务中心、检材加载页、镜像信息页 | `task_list`、`task_status`、`task_cancel`、`task-entry`；`task-lifecycle`、`task-progress` |
| 主机路径 | 拖放添加检材 | `system_path_info`（判断拖入的路径是否为目录） |

下列命令目前没有桌面调用方（部分在 `src/lib/ipc/` 保留了类型化封装），上表的通配符不包括它们：`image_bad_regions`、`os_detect`、`case_option_query` / `case_option_save`、`filedb_*`、`fs_stat`、`fs_dir_stats`、`fs_digest_load` / `fs_ftype_load`（整镜像兼容入口）、`fs_streams` / `fs_stream_preview` / `fs_stream_export`、`fs_usn_journal*` / `fs_ext4_journal*`、`fs_timeline_export`、`timeline_range`、`carve_latest_scan`、`sched_evidence_post_actions_set`、`module_summary` 与 `reveal_path`。它们大多是 CLI 命令的后端，其余都可经 `lovelycarve-cli rpc <命令名>` 调用（`rpc --list` 列出全部）。

## 扩展流程

新增跨 IPC 功能通常需要同一改动完成：

1. `src-tauri/src/core/` 增加核心逻辑。
2. `src-tauri/src/commands/` 增加命令 wrapper（`#[cfg_attr(feature = "desktop", tauri::command)]`，宿主参数使用 `crate::host` 类型，检材、节点和卷标识使用 `ImageId` / `NodeId` / `VolumeKey`）。
3. `src-tauri/src/lib.rs` 注册到 `tauri::generate_handler!`。
4. 新命令自动可经 CLI 的 `rpc` 调用；常用于命令行的功能另在 `src-tauri/src/cli/cmd/` 的命令树中增加专门命令（地址参数、文本输出与 `meta_of` 登记）。
5. `src/lib/ipc/<domain>.ts` 增加类型化封装，标识参数使用 `src/lib/ipc/ids.ts` 的类型。
6. 组件或 composable 调用封装。
7. 运行 `just ipc-check`、`just typecheck`、`just test-fe`、`just build-fe` 和相关 Rust 检查，完整矩阵见 [贡献指南](../CONTRIBUTING.md)。

事件需要明确的 payload、归属、清理和错误处理；插件能力与 QR/OCR 等可选能力要显示准确的可用状态。新增入口必须有已注册的后端命令，不保留“暂未接入”的空壳菜单。修改后检查切换镜像、面板卸载与迟到响应，避免旧任务的结果写入新的上下文。

### 插件结果发布互斥

插件运行把记录写进暂存运行；调度器提交前按 `(task_id, seq)` 校验执行归属，并获取每次执行独立的发布锁。暂存运行的发布（替换同一作业的上一次结果）、时间线投影与任务终态提交在锁内完成；取消、看门狗与案件解绑获取同一把锁后撤销执行。已撤销的迟到结果不能发布，暂存运行随之删除；已经开始发布的执行收尾后控制面重新判定状态。任务台账提交失败时按精确 run_id 删除刚发布的运行，不回删同一作业的其他运行。不同检材的发布不使用全局锁。

直接文件分析复用案件代际与检材移除的发布门；分析开始时捕获案件目录与代际，结束时重新验证并持锁写入，避免旧调用写入新案件。

### F2FS / EROFS 只读卷

固定超级块探测位于 `evidence::partitions::flashfs`，卷接入复用 `filesystem::volumes::rom_images` 的
泛型路径适配器、分区边界源与缓存会话。独立 `f2fs-reader` 维护校验后的 checkpoint、NAT 和
多级 node 寻址；`lamfold-erofs` 维护受限 inode / 解压缓存。`FoldFrontend::timestamps` 默认返回
未知角色，F2FS / EROFS 提供其实际记录的 UTC 秒 / 纳秒，宿主转换展示文本。没有新增全局
每检材缓存，所有读者随 FsSession / 证据引用释放。支持与验证见 [F2FS](formats/F2FS.md) /
[EROFS](formats/EROFS.md)。

### QNX4 / QNX6 只读卷

`evidence::partitions::qnx` 按根 inode / 超级块结构识别格式；`qnx-reader` 通过既有 `rom_images` 泛型适配器接入有界源、分区与路径身份。QNX4 缓存验证后的 extent 链并按逻辑末端二分定位，QNX6 选择 CRC 有效且几何一致的最新提交代际，共用有深度和容量上限的 inode / 长名 / 文件树读取。符号链接不在宿主跟随，原始证据字节不变；范围、流式、哈希和导出使用同一映射。支持范围见 [QNX](formats/QNX.md)。

### UDF 只读卷

`evidence::partitions::udf` 校验盘首 / 盘尾 anchor tag 与 CRC；`lamfold-udf` 复用 `rom_images` 有界源和路径适配器，校验同一 VDS 的单物理分区映射、FSD、FE / EFE 和 AED 续链。节点使用分区相对 ICB LBA，缓存清理不改变 inode / 硬链接身份；路径节点保留源分区 ID。范围、流式、哈希与导出共享映射，未知时区保持未知。每卷缓存随 FsSession 释放，没有新增全局缓存。支持范围见 [UDF](formats/UDF.md)。

### Minix 只读卷

`evidence::partitions::minix` 校验固定超级块与位图容量，`minix-reader` 复用 `rom_images` 有界源 / 路径适配器。每卷持有有上限的 inode 和 metadata block 缓存；范围读按目标 zone 遍历最多三级间接块，zone 大于 block 时只取第一个 block 的指针。inode / zone 分配位与物理范围一起校验，稀疏指针才返回零。V1 不虚构访问 / 变更时间；路径、硬链接和快照保留源分区与 inode 身份，缓存随 FsSession 释放。支持范围见 [Minix FS](formats/MINIX.md)。
