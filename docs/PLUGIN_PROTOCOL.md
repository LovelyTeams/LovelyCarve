# LovelyCarve 插件协议

LovelyCarve 插件包由包描述 `plugin.json`、语言包和一个原生动态库（`.dll` / `.so` / `.dylib`）组成；不需要代码的分析器可以写成没有库的[声明式插件包](#声明式插件包)。插件声明自己：身份、若干**分析器**、找出目标的**探测器**，以及分析器产出的记录类型；构建把这份声明写成包内的 `plugin.json`。每个分析器在一个目标上运行——一个识别出的操作系统、探测器在检材上找到的目标（如一个浏览器配置目录）、整个检材或用户选中的文件，各自调度、发布与重跑，也可以读取其他分析器的结果。插件通过只读视图、文件句柄与宿主服务读取检材，拿不到检材路径；分析结果是带类型的**记录**，按插件声明的记录结构存进检材的 `records.db`。

公开的契约只有两样：[C ABI](#c-abi-v1)（入口符号与函数表）与 [`plugin.json`](#pluginjson) 的格式。每个任务的插件实例运行在独立的 `lc-plugin-host` 进程里，LovelyCarve 与它交换的帧（下文的方法与载荷）随应用一起发布，由 SDK 实现，插件作者不直接面对。只加载 SDK 0.4 构建的插件包（描述格式 3）：SDK 0.3 及更早的插件包（`plugin.toml`）会被拒绝并提示重新构建；它们写下的结果仍可读（见[旧版本数据](#旧版本数据)）。

## 插件包

```text
org.example.demo/
├── plugin.json        # 包描述：构建时从库导出的身份、分析器、记录结构与图标
├── demo.dll           # 库（Linux 为 libdemo.so，macOS 为 libdemo.dylib）
├── README.md          # 可选：说明文档，「设置 → 插件」的详情中显示
└── locales/
    ├── en.toml        # 英文标签
    └── zh-CN.toml     # 可选：描述无字段承载的中文名（如分类名）
```

### 发现

LovelyCarve 启动时扫描以下根目录，每个根目录本身可以是插件包，也可以包含若干插件包目录：

1. 用户数据目录的 `plugins`（安装位置，排在最前）；
2. 程序目录旁的 `plugins`（安装包附带的内置插件）；
3. 环境变量 `LOVELYCARVE_PLUGIN_DIR` 指定的目录；
4. 开发构建另外扫描当前目录的 `plugins` 与仓库的 `plugins/`。

同一插件 ID 以先扫描到的为准。`plugin.json` 或语言包无效的插件包不会加载，原因列在「设置 → 插件」：描述缺少插件图标或记录类型图标（见[图标](#图标)）、哈希与内容不符（被手工修改过）、`requires.host` 不满足当前版本时同样不加载；只有 `plugin.toml` 的插件包得到“请用 SDK 0.4 重新构建”的提示，描述格式更新的插件包提示需要更新的 LovelyCarve。

发现即信任：没有审批或停用开关。插件目录的 SHA-256 指纹只用于展示，首次列出插件时计算（上限 10,000 个文件、512 MiB），不参与执行判断。已加载的库不会卸载，替换库文件需要重启应用或重新安装插件包。

### 安装与卸载

`.lcpkg` 是插件包目录的 ZIP 压缩包：`plugin.json` 位于压缩包根部，或位于唯一的顶层目录中。压缩包最多 4096 个条目、单个条目 512 MiB、压缩包与解压后总计各 2 GiB；条目路径必须是包内的普通相对路径（不含 `..`、绝对路径、链接、Windows 设备名、保留字符或结尾的点与空格），同一路径（不区分大小写）只能出现一次。

安装分两步，插件包中的代码在用户确认之前不会运行：

1. **检视**（`plugin_inspect`）：只读出压缩包里的 `plugin.json`、语言包与说明文档，按发现时的规则校验，并计算压缩包和当前平台库文件的 SHA-256。结果列出插件 ID、名称、版本、说明、发布者、许可证、权限、内存上限、分析器（目标与产出的记录类型）、依赖的插件包与宿主服务、记录类型数、SDK、描述哈希与两个摘要，以及与已安装版本的关系：`new`（未安装）、`upgrade` / `downgrade`（按语义化版本比较）、`reinstall`（同版本、同一个库；声明式插件包为同一份描述）或 `rebuild`（同版本号、不同的库或描述）。内置同 ID 插件、没有当前平台的库（声明式插件包不需要库）或没有安装目录时，检视结果带上不能安装的原因。
2. **安装**（`plugin_install`）：必须带上检视报告的压缩包 SHA-256，字节不同就拒绝。宿主先解压到安装根目录下的 `.staging-*` 临时目录并再次校验，然后在 `lc-plugin-host` 中启动这份暂存的插件一次（声明式插件包由执行库启动），按每次运行相同的规则核对它的 `plugin.hello`（插件 ID 与描述哈希），通过后才以 `<安装根目录>/<插件 ID>` 原子替换。任何一步失败，已安装的版本保持原样。

不能检视或安装时，错误带一个原因（IPC 错误的 `context.reason`，界面据此给出说明，原始诊断一并显示）：`invalidArchive`（压缩包无效）、`invalidPackage`（`plugin.json` 或语言包无效）、`noLibrary`（没有当前平台的库）、`bundled`（内置插件不能替换）、`changed`（压缩包在检视后被修改）、`libraryRejected`（库未通过启动校验）、`inUse`（旧版本仍被运行中的任务占用）、`noInstallRoot`（没有安装目录）。

内置插件不能被替换或卸载。卸载删除插件包目录；已发布的分析结果保留在案件里，结果树与列名继续使用存下的标签。中断的安装留下的 `.staging-*` / `.old-*` 目录在发现时跳过，满一小时后于下次启动时删除（更新的目录可能属于另一个正在安装的进程）。

### 日志

插件进程的 stderr 记入 LovelyCarve 日志（target `plugin`），同时写入程序目录下的 `logs/plugins/<插件 ID>.log`（8 MiB 轮转、保留一代）。SDK 的日志调用带 `ERROR` / `WARN` / `INFO` / `DEBUG` 前缀，加载器自身的诊断记为 `HOST`。

## plugin.json

包描述不手写：插件在代码中声明自己（见 [Rust SDK](#rust-sdk)），插件构建（`just build-plugins`）运行 `lc-plugin-host --describe --library <库>`，把库报告的描述写成 `plugin.json` 并填上 `library`。发现、检视与插件市场只读这个文件。

```json
{
  "format": 3,
  "id": "org.example.demo",
  "name": "示例插件",
  "version": "1.2.0",
  "description": "示例系统的用户与登录记录",
  "publisher": "Example Labs",
  "license": "MIT",
  "sdk": "0.4.0",
  "requires": { "host": ">=1.7.0", "plugins": [{ "id": "org.example.base", "version": ">=1.2" }], "services": ["sqlite@1"] },
  "library": "demo",
  "memory": "1GiB",
  "icon": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\">…</svg>",
  "analyzers": [
    {
      "id": "users",
      "label": "用户列表",
      "target": "os.linux",
      "category": "baseinfo",
      "emits": ["demo.user", "profile.fact"],
      "provides": ["hostname"],
      "inputs": ["etc/passwd", "home/*/.bash_history"],
      "options": [
        { "id": "items", "type": "multi", "label": "子项", "choices": [{ "id": "users", "label": "用户" }, { "id": "groups", "label": "用户组" }] }
      ]
    },
    {
      "id": "history",
      "label": "浏览历史",
      "target": "app.chrome",
      "emits": ["demo.visit"],
      "inputs": ["History"]
    },
    {
      "id": "logins",
      "label": "账户登录",
      "target": "os.linux",
      "emits": ["demo.login"],
      "reads": [
        { "type": "demo.user", "fields": [{ "id": "name", "kind": "text" }] },
        { "type": "@account", "fields": [{ "id": "id", "kind": "text" }], "optional": true, "scope": "evidence",
          "provided_by": { "id": "org.example.base", "version": ">=1.2" } }
      ]
    },
    {
      "id": "mail",
      "label": "邮件文件",
      "target": "file",
      "emits": ["demo.mail"],
      "extensions": ["eml", "msg"],
      "mime_types": ["message/rfc822"]
    }
  ],
  "detectors": [
    {
      "kind": "app.chrome",
      "on": "os.windows",
      "roots": ["Users/*/AppData/Local/Google/Chrome/User Data/*"],
      "markers": ["History"],
      "label": "Chrome {1}/{2}"
    }
  ],
  "records": [{ "type": "demo.user", "label": "用户", "icon": "<svg …>", "fields": [{ "id": "name", "label": "用户名", "kind": "text", "key": true }] }],
  "hash": "fnv1a64:3f0c…"
}
```

| 字段 | 说明 |
| --- | --- |
| `format` | 描述格式，必须为 `3` |
| `id` | 1–128 个 ASCII 字母、数字、`.`、`-`、`_` |
| `name` | 中文名，1–256 个字符 |
| `version` | 语义化版本（`1.2.0`、`2.0.0-rc.1`），取自插件 crate 的 `Cargo.toml`，用于比较已安装与待安装的版本 |
| `description` / `publisher` / `license` | 可选：一行说明（最多 1024 个字符，`plugin.description` 键翻译）、发布者与许可证（SPDX 表达式，取自 crate 的 `license`；各最多 128 个字符） |
| `sdk` | 构建库的 SDK 版本 |
| `requires.host` | 可选：对 LovelyCarve 版本的语义化版本要求，不满足时不加载 |
| `requires.plugins` | 构建写入：读取限定了产出插件（`provided_by`）的插件包与版本要求，同一插件的多个要求以 `, ` 合并。缺少或版本不满足时照常安装，读取它的分析器不可用 |
| `requires.services` | 调用的宿主服务（见[宿主服务](#宿主服务)）：`sqlite@1`、`text@1`、`plist@1`、`registry@1`，各写一次；调用未声明的服务以 `SERVICE_NOT_DECLARED` 失败 |
| `library` | 构建写入：包目录内的相对路径；没有库扩展名时按平台补前后缀。[声明式插件包](#声明式插件包)没有库，不写这一项 |
| `memory` | `64MiB`–`64GiB`，缺省 `2GiB`，Windows 以 Job Object 强制 |
| `permissions` | `file_materialize`：允许 `file.materialize`；`network`：向加载器声明联网意图（`LOVELYCARVE_NETWORK_PERMISSION`），不是操作系统防火墙 |
| `icon` | 插件图标（见[图标](#图标)） |
| `analyzers[].target` | 目标类型（见[目标与探测器](#目标与探测器)）：`os.<系统族>` 是一个识别出的该族系统（识别给出 `linux`、`windows`、`macos`、`ios`、`esxi`、`mikrotik`、`openwrt`、`dingtalk`、`dji`），`os.*` 是任一识别出的系统；`<命名空间>.<类型>`（`app.chrome`）是探测器找到的目标，`<命名空间>.*` 是该命名空间的全部类型；`evidence` 是检材的全部卷，`file` 是用户选中的文件。没有系统或探测器产出的类型照样接受，只是没有目标 |
| `analyzers[].emits` | 分析器产出的记录类型，至少一种，都要在 `records` 中描述；发布画像事实的分析器另含 `profile.fact`。宿主只存这些类型 |
| `analyzers[].category` | 结果树分类，缺省 `analysis` |
| `analyzers[].trigger` | `auto` 的分析器在检材上线或所需事实发布时自动建任务；缺省 `manual`，`file` 目标只能手动 |
| `analyzers[].provides` / `requires` | 成功运行后发布的画像事实 / 自动运行等待的画像事实（见[画像事实与自动任务](#画像事实与自动任务)） |
| `analyzers[].reads` | 读取的其他分析器的记录，最多 32 个（见[读取其他分析器的结果](#读取其他分析器的结果)）；`file` 目标的分析器不能读取，也不能读取自己产出的类型 |
| `analyzers[].inputs` | 系统、探测器目标与检材目标的输入路径模式（最多 64 个），宿主在运行前解析成输入文件；探测器目标的模式在它的目录下匹配，检材目标的模式在每个卷下匹配 |
| `analyzers[].extensions` / `mime_types` | 仅 `file` 目标：接受的扩展名（小写、无点）与 MIME |
| `analyzers[].internal` | 默认任务列表中隐藏 |
| `analyzers[].single_instance` | 缺省 `true`：同一作业最多一个未结束的任务 |
| `analyzers[].options` | 运行前可选的选项，`type` 为 `multi`、`choice`、`flag` 或 `text`；`multi` / `choice` 必须有 `choices`，`default` 类型须与 `type` 一致；`multi` 不选即全部 |
| `analyzers[].sqlite` / `lines` / `keyvalue` | 仅声明式插件包：分析器的引擎规则（见[声明式插件包](#声明式插件包)），三者取一 |
| `detectors` | 找出目标的规则（见[探测器](#探测器)）；一个插件最多 64 个 |
| `records` | 全部记录结构（见[记录结构](#记录结构)），含 SDK 内置的画像事实类型 `profile.fact` |
| `hash` | 描述哈希：去掉 `library` 与 `hash` 后的 MessagePack 编码的 FNV-1a 64（`fnv1a64:` 前缀） |

一个插件最多 256 个分析器。描述中的名称与标签是中文默认值；其他语言放在 `locales/` 中。哈希覆盖 `library` 以外的全部内容，手工修改过的描述不能加载。

## 目标与探测器

分析器只声明它要的目标类型；目标由宿主在检材上找出来。一个目标有类型、检材内稳定的 ID、显示名、找到它的上级目标，以及它在所读视图里的目录：

| 目标 | 类型 | ID | 视图与目录 |
| --- | --- | --- | --- |
| 识别出的系统 | `os.<系统族>` | `<系统族>@<位置>`：`linux@part:2`、`linux@part:3/@`、`ios@root/iphone` | 系统视图，目录为视图根 |
| 探测器找到的目标 | 探测器的 `kind`（`app.chrome`） | `<类型>@<卷键>/<卷内路径>`：`app.chrome@part:3/Users/alice/AppData/Local/Google/Chrome/User Data/Default` | 所在系统的系统视图（在整个检材里找到的用检材视图），目录为找到的目录 |
| 整个检材 | `evidence` | 空 | 检材视图 |
| 选中的文件 | `file` | 文件节点 ID | 无视图 |

系统族只在系统识别中定义，分析器的目标不按清单校验；系统的 ID 来自识别，与此前相同。探测器目标的 ID 取它在卷内的位置，与系统怎样挂载这个卷无关；同一个目录经两个上级找到时（两个系统挂载同一个 `/home`），只保留第一个。

### 探测器

探测器是声明式规则，由宿主求值，不运行插件代码：

```rust
Detector::new("app.chrome")
    .on("os.windows")
    .roots(["Users/*/AppData/Local/Google/Chrome/User Data/*"])
    .marker("History")
    .label("Chrome {1}/{2}")
```

| 字段 | 说明 |
| --- | --- |
| `kind` | 找到的目标类型：一个 `<命名空间>.<类型>`，不能用 `os` 命名空间，也不能带 `*` |
| `on` | 在哪里找：`evidence`（检材视图，顶层是卷键）、`os.*` 或 `os.<系统族>`（每个这样的系统的系统视图） |
| `roots` | 1–16 个目录模式，是上级视图里的路径；`*`、`?` 只在一级名称内匹配，字母按 ASCII 大小写不敏感，不允许 `**` |
| `markers` | 最多 16 个相对路径，匹配的目录必须都含有（`History`）；不带通配符 |
| `label` | 目标的显示名；`{n}` 是第 n 个带通配符的路径段匹配到的名称，必须是每个模式都有的段 |

匹配模式且含有全部标记的目录各成为一个目标，按路径排序。一个探测器在一个上级目标上最多找到 1024 个目标、列出 4096 个目录，到上限即停下并记一条警告；只看现存的目录，读不出的目录跳过。SDK 与宿主用同一套规则（`DetectorDescriptor::find`），测试工具 `Harness::detect` 在本地目录上得到与宿主相同的结果。

探测在列出检材的目标时进行（`sched_targets_list`、建目标任务、检材上线建自动任务），结果按检材缓存在内存中；已安装插件的探测器变化后再次列出时重新探测，卸载检材时随 `remove_image_runtime` 清除。

## 记录结构

分析结果由带类型的记录组成。每种记录类型有一份结构（`RecordSchema`）：

```json
{
  "type": "linux.login",
  "label": "登录记录",
  "title": "{user} @ {terminal}",
  "icon": "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\">…</svg>",
  "group": "user",
  "fields": [
    { "id": "user", "label": "用户", "kind": "text", "key": true },
    { "id": "terminal", "label": "终端", "kind": "text" },
    { "id": "time", "label": "登录时间", "kind": "timestamp", "timeline": "login" },
    { "id": "raw", "label": "原始记录", "kind": "json", "hidden": true },
    { "id": "result", "label": "结果", "kind": "enum", "choices": [{ "id": "ok", "label": "成功" }] }
  ]
}
```

- `type` 是带命名空间的小写标识（`linux.login`）；一个插件最多 256 种记录类型，每种最多 128 个字段。
- 字段类型（`kind`）决定存储、显示、排序与检索：`text`、`int`、`float`、`bool`、`timestamp`、`size`（字节数）、`duration`（秒）、`path`、`hash`、`ip`、`enum`、`list`（文本列表）、`json`，以及下表的结构化类型。文本类值最长 256 KiB，`list` 最多 4096 项，`json` 最深 8 层、4096 个条目。宿主拒绝不合结构的批次；Rust SDK 先把检材里超出字段范围的值截断（文本、列表）或留空（如不在地球上的坐标），运行结束时每个字段记一条 `VALUE_UNFIT` 告警，类型不对仍是分析器的错误。
- `key` 字段组成记录身份与缺省标题；`title` 是基于字段 id 的标题模板，枚举写作取值的名称、位置写作坐标、文件写作路径，没有值的字段连同它前面的空格省略；`hidden` 字段默认不作为表格列显示，用户可在表格的「显示列」中开启，详情中始终列出，适合原始值、记录序号、依赖列表这类辅助字段；`category` 覆盖结果项的分类；`icon` 是结果项的图标（见[图标](#图标)），插件注册的每种记录类型都必须有。
- `timestamp` 值为 RFC 3339。带时区偏移的时间可设 `timeline` 角色（`login`、`modified` 等），并投影到案件时间线；没有偏移的本地时间（时区未知）照常存储、显示与排序，但不进入全局时间线，避免被当作 UTC。

| 类型 | 值 | 说明 |
| --- | --- | --- |
| `ref` | `{ <字段 id>: 文本 / 整数 / 布尔 }` | 另一条记录的 key 字段取值（1–16 个）；字段的 `references` 写被引用的记录类型（`FieldSchema::references`） |
| `file` | `{ root, path, offset?, length?, mime?, node? }` | 检材中的一个文件或其中一段字节：`root` 是卷键、`path` 是卷内路径；CLI 输出另附它的检材地址 |
| `blob` | `{ id, mime }` | 运行经 `run.blob` 上传的字节（插件解出的图片、语音）：单个最多 16 MiB，一次运行合计 1 GiB，超出的值被拒收并记告警 `blob_refused`，记录里该字段为空。读取时值为 `{ mime, size, sha256 }`，字节经 `analysis_record_blob` 读出 |
| `geo` | `{ lat, lon, accuracy? }` | 纬度、经度（度）与可选的精度（米） |
| `url` | 文本 | 带 scheme 的地址（`https:`、`file:`……），按文本检索 |

宿主为每种记录类型建一张类型化的表（时间戳另有排序列，`blob` 另存 MIME 与 SHA-256），按字段类型排序与检索；结构随结果一起保存，插件卸载后结果仍可读。

### 特征

特征是跨插件约定的一组角色，记录结构声明自己的哪些字段担任这些角色（`traits`），读取方即可按特征读取任何实现它的类型（`@account`），不必认识产出它的插件：

| 特征 | 角色（必填在前） |
| --- | --- |
| `account` | `id`（text、hash、enum、int、path、ip），`name`（text） |
| `contact` | `id`，`name`，`account`（同 `id` 的类型） |
| `location` | `position`（geo），`time`（timestamp） |
| `web_visit` | `url`（url），`title`（text），`time` |
| `call` | `party`（同 `id` 的类型），`time`，`duration`（duration），`direction`（enum、text、bool） |
| `message` | 即 `messages` 展示角色：`body`，`time`，`sender`，`outgoing` |

角色引用的字段必须存在且类型相符，一个字段可担任多个特征的角色。Rust SDK 写作 `schema.implements("account", [("id", "uid"), ("name", "name")])` 或 `#[record(account(id = "uid", name = "name"))]`。

### 展示角色

记录结构可选 `properties` 指定纵向属性展示：`value` 是主值字段 id，`label`（可选）是属性名字段 id，
`secondary`（可选）是属性名下方的辅助字段 id；没有 `label` 时使用主值字段的标签。所有未标 `hidden` 的字段
必须且只能分配一个角色，不能引用 `hidden` 字段。省略 `properties` 时默认横向表格。
Rust SDK 使用 `schema.properties(PropertyLayout::new("value").label("name").secondary("key"))`；
单字段时区可以写成 `schema.properties(PropertyLayout::new("timezone"))`。

记录结构还可以声明三种展示角色：

| 角色 | 字段要求 | 效果 |
| --- | --- | --- |
| `messages` | `body`（text）必填；`time`（timestamp）、`sender`（text / enum）、`outgoing`（bool）可选；只有 `outgoing` 可以是 `hidden` 字段，每个字段只担任一个角色 | 「对话视图」：每条记录一个消息气泡，头部是发送方与时间，`outgoing` 为真的消息（本机发出）在右侧，日期变化处插入日期分隔；其余未标 `hidden` 的字段列在气泡下方。声明后结果项默认以对话视图打开 |
| `group` | text、enum、bool、int、path、ip 或 hash 字段 | 结果树在该记录类型下按字段取值列出子项（如短信的文件夹、日历的日历名、命令历史的用户），各带条数，记录多的在前，最多 200 项；没有值的记录归为一项。选中子项时表格、筛选、导出都只取该值的记录 |
| `deleted` | bool 字段 | 字段为真的记录视为已删除：结果树以“红色已删除数 / 总数”计数，表格与对话视图把它们标红并加删除徽章 |
| `media` | `field`（file 或 blob 字段）必填，`caption`（text 字段）可选 | 表格以缩略图显示该字段，可切换「相册视图」；详情中查看图片、播放音视频（可拖动进度）；对话视图把它作为消息的附件。网页播放不了的格式（AMR、SILK 等）只显示类型，可经 CLI `results export --media` 导出 |

Rust SDK 写作 `schema.messages(MessageLayout::new("content").time("time").sender("number").outgoing("sent"))`、`schema.group("folder")`、`schema.deleted("deleted")`、`schema.media(MediaLayout::new("photo").caption("name"))`，或在 `#[record(...)]` 中写 `messages(body = "content", time = "time", sender = "number", outgoing = "sent")`、`group = "folder"`、`deleted = "deleted"`、`media(field = "photo", caption = "name")`。

展示声明随结构保存到结果库，插件卸载后仍可用。已安装插件的新展示声明只在旧结果中未标 `hidden` 的字段 id 与类型
完全兼容时用于阅读，不重写已有记录。用户可以切换阅读方式；切换不会改变排序、检索、分页或导出内容。

表格视图的「显示列」只改变表格的列：初始是未标 `hidden` 的字段，用户可以隐藏任一列（至少保留一列）或开启
`hidden` 字段。选择按插件与记录类型保存在本机，只记与声明不同的部分：用户没有选过的字段（包括插件新版本新增的字段）
跟随插件的声明。属性视图、对话视图、展示角色的校验与导出只看声明，不受显示列影响。

## 图标

每个插件都必须有图标：插件自己一个，注册的每种记录类型各一个（SDK 内置的画像事实类型除外，它不在结果树中出现）。图标是 SVG 文档，编译进插件库，不作为插件包里的单独文件：

```rust
Plugin::new("org.example.demo")
    .icon(include_str!("../icons/plugin.svg"))
    .schema(RecordSchema::new("demo.user", "用户").icon(include_str!("../icons/user.svg")) /* … */)
```

`#[derive(Record)]` 写作 `#[record(id = "demo.user", label = "用户", icon = "icons/user.svg")]`，路径相对 crate 的 `Cargo.toml`，宏用 `include_str!` 把文件编进库。库在 `plugin.hello` 的描述中报告插件图标（`icon`）与每个记录结构的图标，构建把它们写进 `plugin.json`；记录类型的图标随结构保存到结果库，插件卸载后结果仍带图标。缺少插件图标或任一记录类型图标时，SDK 拒绝报告插件（`--describe` 与握手都失败），宿主也拒绝加载这样的 `plugin.json`。

`Plugin::icon`、`RecordSchema::icon` 与声明式插件包把图标中的换行一律存为 LF：CRLF 与单独的 CR 换成 LF，与 XML 解析器读到的相同。启用 `core.autocrlf` 的 Windows 检出上构建的库因此与 Linux、macOS 上的构建报告相同的描述哈希和记录结构哈希，同一案件在不同系统上分析时，一种记录类型只登记一个结构版本。宿主按原样读取 `plugin.json`，不改写其中的图标。

LovelyCarve 把图标当作图片显示（`data:` URL 的 `<img>`），从不把 SVG 插入页面：其中的脚本不会运行，外部引用不会加载。SDK 与宿主用同一组规则校验：

- 一个 `<svg>` 根元素，带 `xmlns="http://www.w3.org/2000/svg"` 与宽高为正的 `viewBox`；文档最多 32 KiB、512 个元素、嵌套 32 层，必须是格式正确的 XML；
- 不含 `script`、`style`、`foreignObject`、`image`、`a`、`iframe`、`audio`、`video` 与动画元素，不含 `on*` 事件属性、文档类型声明或自定义实体；
- `href` 与 `url(...)` 只能引用图标自身的元素（`#id`）；
- 不使用 `currentColor`：图片里没有可继承的文字颜色，颜色要写在 SVG 里。

图标在结果树（16–22 px）、运行信息、插件列表、安装确认与快速分析中显示，要在亮色与暗色界面上都清楚可辨；带底色块的彩色图标最稳妥。同一插件的记录类型图标应彼此区分。

## 语言包

`locales/<语言>.toml` 是键值表，键使用稳定 id：

| 键 | 内容 |
| --- | --- |
| `plugin.name` | 插件名 |
| `plugin.description` | 插件说明 |
| `analyzer.<分析器>` | 分析器名 |
| `category.<分类>` | 分类名（描述没有分类名字段，中文名也放在 `zh-CN.toml`） |
| `option.<分析器>.<选项>`、`option.<分析器>.<选项>.<选项值>` | 选项及其取值 |
| `record.<记录类型>`、`field.<记录类型>.<字段>` | 记录类型与列 |
| `choice.<记录类型>.<字段>.<取值>` | 枚举字段的取值 |

文件名形如 `en.toml`、`zh-CN.toml`；单个键最长 256 字节、文本最长 4096 字节。界面按当前语言取包内译文，缺失时显示插件声明的中文。常见分类（`baseinfo`、`system`、`browserinfo` 等）由 LovelyCarve 命名。

## C ABI v1

库导出 `lovelycarve_plugin_v1`。宿主传入自己的函数表（`call`、`free_buffer`、`log` 与不透明上下文），得到插件函数表（`describe`、`call`、`cancel`、`free_buffer`、`destroy` 与不透明实例）。每张表以 ABI 版本和结构体大小开头，版本不支持时握手失败。`plugins/sdk/include/lovelycarve_plugin.h` 为 C / C++ 声明布局，`plugins/sdk/src/abi.rs` 是参考定义。

- `describe(instance, out)` 填 `plugin.hello` 的载荷：协议版本与包描述（`{protocol, descriptor}`，`descriptor` 即 `plugin.json` 的结构，`library` 为空）。
- 插件调用 `call(instance, call_id, method, params, out)` 在调用线程上执行一个宿主 → 插件方法，`out` 填 MessagePack 结果（`LC_STATUS_OK`）或 `{code, message}` 错误（`LC_STATUS_ERROR`）；`call_id` 供 `cancel` 使用。
- 宿主调用 `call(context, method, params, out)` 以同样方式服务一个插件 → 宿主方法。
- 回复缓冲由被调方填充、调用方通过被调方的 `free_buffer` 释放，两侧可用不同分配器。
- 所有函数都可能被多线程并发调用；调用可重入：插件调用中可以发起宿主调用。
- 重启后入口可能再次被调用以创建新实例，旧实例可能仍在收尾；实例不得共享进程级全局状态。
- panic 等内部故障不得越过边界；Rust SDK 把它们报告为 `PLUGIN_PANIC`。

C / C++ 插件按本文手写载荷：载荷是以字段名为键的 MessagePack map，未知字段被忽略，可选字段可以省略。

## 传输与握手

LovelyCarve 以 `lc-plugin-host --library <库>` 启动加载器（在程序目录查找；开发构建另查 `plugins/target/{debug,release}`；`LOVELYCARVE_PLUGIN_HOST` 可覆盖位置）。加载器把宿主请求转成工作线程上的插件调用，把插件的宿主调用转成发回 LovelyCarve 的请求：

- stdin 是协议输入、stdout 是协议输出、stderr 是日志；
- 每帧是 4 字节大端长度加 MessagePack，帧版本字段为 `3`，单帧上限 8 MiB；
- 宿主请求 ID 为偶数，加载器请求 ID 为奇数；二进制数据使用 MessagePack bin，不用 Base64；
- 读写循环在等待回复期间保持运行，插件处理宿主请求时可以继续调用宿主；
- 宿主最多 256 个待回复的出站请求，同时处理最多 16 个插件 → 宿主请求。版本、ID 奇偶、重复 ID、超大帧或意外消息会关闭连接并让待回复调用失败。超过帧上限的回复返回 `RESOURCE_LIMIT`。

加载器的第一条消息是奇数 ID 的 `plugin.hello`（库的 `describe` 输出：协议版本与包描述）。宿主按 `plugin.json` 的规则校验这份描述，核对插件 ID 与描述哈希后回复 `{protocol: 3, host, version}`；协议不符、ID 不符、描述无效或哈希与 `plugin.json` 不符（库与描述不是同一次构建）都会结束启动，并提示重新构建插件包。握手必须在 5 秒内完成。

## 分析运行

每个任务运行一个分析器：启动一个专属插件实例（独立的 `lc-plugin-host` 进程，带描述的内存上限）；同一插件的多个任务并行运行，停止一个任务只结束它自己的进程。宿主先准备运行，再发送 `run.start`：

1. **目标与视图**：系统目标打开所选系统的系统视图；探测器找到的目标打开所在系统的系统视图（在整个检材里找到的打开检材视图），目标的 `root` 是它的目录；检材目标打开检材视图；文件目标没有视图，输入就是选中的文件。
2. **输入**：系统、探测器目标与检材目标按描述的 `inputs` 在视图中查找文件（探测器目标的模式加上它的目录前缀，检材目标的模式加上 `*/` 前缀、在每个卷下匹配），按路径排序，最多 100,000 个；打不开的输入与读不出的目录记为告警。
3. **选项与画像事实**：用户选项按描述校验，缺省值补齐；画像事实取整个检材、所在系统（探测器找到的目标）与该目标已发布的事实，越近的越优先。
4. **暂存运行**：在 `records.db` 中写入一条暂存运行，记录插件版本、目标、选项、事实、输入清单、描述哈希，以及任务实例加载的库文件的 SHA-256（实例启动、库文件被占用后计算；版本号与描述哈希由插件自报，同版本号的不同构建靠它区分），并登记分析器声明产出的每种记录类型（条数从 0 开始，没有产出的类型也能读到这次运行）。

```text
run.start  → { run_id, analyzer, target: TargetInfo, view?: ViewInfo, inputs: [FileInfo], options, profile, locale }
           ← { summary? }
TargetInfo = { kind, id, label, parent?, root? }     # os.linux / app.chrome / evidence / file
ViewInfo   = { view_id, label, system?: { id, family, product, version?, root }, mounts: [{ path, root, source }] }
FileInfo   = { file_id, name, size, mime?, view_path?, root?, root_path?, node_id?, deleted, timestamps }
```

`target` 是运行的目标（见[目标与探测器](#目标与探测器)）：`parent` 是探测器目标所在的系统，`root` 是它在视图里的目录；文件运行没有 `view`。`locale` 是界面语言，供插件自己生成的文字使用。单次运行最长 24 小时；进度上报让调度器的看门狗知道运行仍在进行。

运行期间插件可以调用：

| 方法 | 载荷 | 说明 |
| --- | --- | --- |
| `run.emit` | `{ run_id, records: [{ type, values, title?, severity?, sources? }] }` → `{ accepted }` | 一批最多 4096 条记录；`values` 按结构字段顺序；只接受分析器 `emits` 声明的类型（SDK 先以 `UNDECLARED_RECORD_TYPE` 拒绝，宿主也只为声明的类型建表）；宿主写入后才回复，批次即背压 |
| `run.warn` | `{ run_id, code, message, file_id? }` | 运行无法完成的部分，随结果保存，不使运行失败；每次运行最多保存 10,000 条 |
| `run.progress` | `{ run_id, current, total?, message? }` | 任务进度 |
| `run.blob` | `{ run_id, blob_id?, mime, size, offset, data }` → `{ blob_id?, refused? }` | 上传 `blob` 字段的字节：首块不带 `blob_id`，声明 MIME 与总大小（超过单值或本次运行的上限时立即拒收并记告警），之后按顺序续传，每块最多 4 MiB；值完整后，记录以 `{ id, mime }` 引用它，未完整或未知的 `id` 使该批记录被拒绝 |
| `records.read` | `{ run_id, source, filters?, cursor?, limit }` → `{ items: [{ id, run_id, type, values, sources? }], cursor? }` | 读取声明的读取（`source` 为记录类型或 `@特征`）：每页最多 1000 条，`values` 只含声明的字段（特征读取为角色），`filters` 是字段相等条件；所固定的上游运行被替换时以 `SOURCE_CHANGED` 失败 |
| `file.read` / `file.readv` | `{ file_id, offset, length }` / `{ file_id, ranges }` | 单次读取最多 4 MiB；`readv` 最多 64 段、合计 8 MiB 减 4 KiB；读到文件末尾截断 |
| `file.materialize` / `file.release` | `{ file_id }` / `{ lease_id }` | 需要 `file_materialize` 权限：在宿主临时目录生成副本；单个文件 4 GiB，每次运行最多 16 个租约、合计 8 GiB；运行结束时全部清理 |
| `view.stat` / `view.open` | `{ view_id, path }` | 节点信息，附它在检材中的位置 `address: { root, path, node_id? }`；或打开文件得到 `FileInfo`。不存在时返回 nil。`file` 字段引用没有读过的文件时用 `address`：打开的文件都算作运行读过的 |
| `view.list` | `{ view_id, path, skip, limit }` → `{ nodes, total }` | 目录分页，每页最多 512 个节点 |
| `view.find` | `{ view_id, patterns, cursor? }` → `{ paths, visited, cursor? }` | 1–64 个 glob 模式（`**` 跨目录，`*` / `?` 限于一级名称，ASCII 大小写不敏感）；游标一次性；每次最多遍历 64 个目录、返回 1024 条路径，总计最多访问 400 万个节点、深度 128；每次运行最多 8 个未完成的查找 |

记录的 `sources` 是来源：`{ root, path, node_id?, offset?, length?, note? }`，`root` 是卷键、`path` 是卷内路径，`note` 说明记录在来源中的位置（如“第 12 行”）。每条记录最多 16 个来源。从视图或输入打开的文件，SDK 自动填写卷键、卷内路径与节点 ID；界面据此定位源文件：记录的右键菜单（定位源文件、复制源文件链接）与详情的「源文件」列出全部来源，表格、属性与对话视图不单列来源。需要在列表里直接读到的路径（如服务的单元文件），声明为字段（`path` 类型）。

运行审计记下运行实际打开的文件：解析出的输入与经视图打开的文件，按首次打开的顺序列出前 10,000 个，计数包括全部。插件读取检材遇到坏扇区时，宿主按检材的容错规则以零填充并记录坏区，这些位置随运行保存（运行审计中的“读不出的源字节”）；完全读不出的位置返回错误。

视图里未删除的目录读不出时，运行记一条 `DIRECTORY_UNREADABLE` 告警，写明目录与读取错误，同一目录只记一次。`view.find` 与输入的查找跳过这样的目录；`view.list`，以及对其中路径的 `view.stat` / `view.open`，以 `VIEW_LIST_FAILED` 失败，错误写明目录与原因。

### 视图

视图是一棵只读路径树，路径为 POSIX 风格、相对视图根：

- **系统视图**：所选系统的系统卷在根部，它挂载的卷出现在挂载点——Linux 按 `/etc/fstab` 匹配 `UUID=` / `LABEL=`（超级块）、`PARTUUID=`（GPT 分区 GUID）、`/dev/mapper/<vg>-<lv>` 与 `/dev/<vg>/<lv>`（LVM 名称），`subvol=` 挂载 Btrfs 子卷；`/dev/sda2` 这类依赖启动顺序的设备路径不映射。Windows 按 `MountedDevices` 的盘符挂载，系统卷同时在自己的盘符下可达。iOS 的数据卷总在 `private/var`，不论提取工具把它放在哪里；本地备份的各个域挂在设备上对应的目录。挂载到同一路径的多个来源叠在一起，名称相同时先列出的优先。
- **检材视图**：检材的每个卷是一个以卷键命名的顶层目录（`part:2/etc/passwd`）；LVM 容器本身不列出，它的逻辑卷各是一个卷。文件夹、压缩包、AD1 等逻辑检材的根卷 `root` 直接是其内容。

名称先精确匹配，再按 ASCII 大小写不敏感匹配；同名时现存条目优先于已删除条目。`stat` / `open` 跟随符号链接（最多 16 跳），绝对链接目标按视图根解析，因此 `/etc/os-release → ../usr/lib/os-release` 或指向另一挂载卷的链接与运行中的系统一致；`list` 不跟随链接。`..` 只在链接目标中生效，不能离开视图。名称中只有 `/` 是分隔符，反斜杠等字符原样匹配；HFS+ 与经典 HFS 名称里的 `/` 写作 `:`，与 macOS 一致。名称自带 `/` 的目录（损坏的卷里可能出现）没有可用的路径，`view.find` 跳过它并记同样的告警。

### 系统识别

识别对检材的每个卷运行操作系统识别；Btrfs 卷与逻辑检材的根卷还会向下探查一级目录（Btrfs 子卷 `@`、文件夹检材中的 `rootfs/`）。每个系统得到一个检材内稳定的 ID（`linux@part:2`、`linux@root/rootfs`）。只有数据卷的 iOS 提取和未加锁的本地备份同样识别为 iOS 系统。识别结果按检材缓存，卸载检材时清除。

## 宿主服务

宿主服务是宿主替插件解析常见格式的方法，与预览共用同一套解析核心：插件不必自带 SQLite、编码检测或注册表解析，读取同样经过视图、容错读取与运行审计。插件包在 `requires.services` 中声明用到的服务，未声明的调用以 `SERVICE_NOT_DECLARED` 失败。文件以 `{ view_id, path }`（视图中的路径）或 `{ file_id }`（已打开的文件或输入）指定；打开得到的句柄属于这次运行，运行结束时全部关闭。

| 服务 | 方法 | 说明 |
| --- | --- | --- |
| `sqlite@1` | `sqlite.open { file, key? }` → `{ handle, encrypted, wal, size, source }`；`sqlite.query { handle, sql, params, offset, limit }` → `{ columns, rows, more }`；`sqlite.deleted { handle, table? }` → `{ rows, omitted }`；`sqlite.close` | 只读打开：数据库经按页读取检材的 VFS 读取，同目录的 `-wal` 一并读入，WAL 里尚未检查点的行可见；`key` 为 SQLCipher 口令或原始密钥（可带兼容版本、页大小与迭代次数）。每次最多返回 1000 行或约 4 MiB，`more` 为真时以 `offset` 续读，语句在各页之间保持打开；只接受只读语句。放不进一次回复的值（约 8 MiB）读作 NULL，该列记一条 `VALUE_TOO_LARGE` 告警，其余的行不受影响。`deleted` 恢复空闲页与空闲块中的已删除记录 |
| `text@1` | `text.open { file, encoding? }` → `{ handle, encoding, from_bom, size, source }`；`text.lines { handle, limit }` → `{ lines: [{ number, offset, text }], done, had_errors }`；`text.close` | 按 BOM、内容检测或指定的编码解码（UTF-8 / 16、GBK、Big5、Shift_JIS……），逐行返回行号与行首在文件中的字节偏移；每页最多 1000 行，解码不了的字节替换为 U+FFFD 并置 `had_errors` |
| `plist@1` | `plist.read { file }` → `{ value, format, source }` | XML 与二进制属性列表；`value` 为 MessagePack 值（`data` 为字节，`date` 为 RFC 3339 文本，归档引用 UID 为 `{ "CF$UID": 序号 }`） |
| `registry@1` | `registry.open { file }` → `{ handle, root, source }`；`registry.key { handle, path }` → `{ name, last_written?, subkeys, values: [{ name, kind, deleted, data }] }`（不存在时为 nil）；`registry.close` | Windows 注册表配置单元：值按类型给出（`REG_SZ` 为文本、`REG_DWORD` / `REG_QWORD` 为整数、`REG_MULTI_SZ` 为文本列表、其余为字节），从单元残留中恢复的值带 `deleted` 标记 |

服务打开的文件（以及 SQLite 的 WAL）记入运行审计的输入；服务读取遇到坏扇区补零的字节与插件自己读取的一样记入这次运行的坏区与“读不出的源字节”。`source` 是该文件的来源，可直接作为记录的来源。

## 读取其他分析器的结果

分析器可以读取其他分析器产出的记录，由宿主按依赖关系安排运行顺序：

```json
{ "type": "demo.user", "fields": [{ "id": "name", "kind": "text" }], "optional": false, "scope": "target", "provided_by": { "id": "org.example.base", "version": ">=1.2" } }
```

| 字段 | 说明 |
| --- | --- |
| `type` | 记录类型，或 `@<特征>`（实现该特征的全部记录类型，见[特征](#特征)） |
| `fields` | 用到的字段（特征读取为角色）及其类型；产出方的结构必须有这些字段，类型相同，或读作 `text` 时产出方为 `path`、`hash`、`ip`、`enum`、`url` |
| `optional` | 可选读取：没有产出方时分析器照常可用，产出方失败也不阻止它运行 |
| `scope` | `target`（缺省）读本目标、其上级目标与整个检材的结果；`evidence` 读检材上全部目标的结果 |
| `provided_by` | 只读这个插件（满足版本要求时）的产出，汇总进 `requires.plugins` |

- **可调度性**：注册表在插件加载后为每个读取找出产出方（产出该类型或实现该特征、字段相符的分析器）。必需读取没有产出方、字段不符、读取关系成环（含经由其他分析器的环），或只能读到不可用的分析器时，分析器不可用：`plugin_list`、`analyze ls` 与快速分析给出原因，建任务被拒绝。
- **按需先跑**：为读取方建任务（手动、批次、重新分析或自动）时，读取范围内每个还没有已发布运行的产出方作业先建任务（它自己的读取同样处理），已有未结束任务的沿用它；读取方的任务行在 `depends_on` 中记下等待的任务（`12,15?`，`?` 为可选读取或画像事实的产出方），任务中心显示「等待依赖」。等待的任务全部结束前不派发；必需读取的产出方失败或被取消时，读取方以“依赖未满足”结束。
- **自动后续**：自动触发的读取方在产出方成功后于同一目标（或整个检材）上建任务。
- **固定与审计**：运行开始时宿主为每个读取固定范围内已发布的运行；`records.read` 只读这些运行，其中一个被替换（产出方重新分析）后以 `SOURCE_CHANGED` 失败。发布时运行记下读过的上游运行（记录类型、运行 ID、插件与版本、库 SHA-256、条数），运行信息列出它们；之后任一上游运行被替换，这次运行即为“过期”，结果树与运行信息标「依赖已更新」，CLI 的 `results` 页头带 `stale`，重新分析读取方即可更新。范围内已发布、但存的结构与读取声明不符的运行（较早的版本缺少所读字段）不被读取，运行开始时各记一条 `UPSTREAM_SKIPPED` 告警。

## 结果发布

运行成功后，宿主在一个事务中把暂存运行发布为该**作业**的当前结果。作业是（插件、分析器、检材、目标），目标是系统或探测器目标的 ID、文件节点或整个检材；运行记下目标的类型（`os.linux`、`app.chrome`、`evidence`、`file`）、ID 与显示名：

- 同一作业的上一次已发布运行变为“已替换”：保留审计行，删除记录及其时间线投影；每个分析器是自己的作业，重跑一个分析器不影响同一目标上其他分析器的结果；
- 带时区偏移、声明了时间线角色的时间戳投影到案件时间线；
- 写入运行摘要、各记录类型的条数、告警数、读不出的源字节与实际打开的文件；
- 失败、取消或超时时丢弃暂存运行；暂存运行带应用实例的所有者标记，异常退出遗留的暂存运行在该检材下一次开始运行时清理。

删除任务会删除它发布的运行及其时间线投影。桌面结果树按检材 → 目标 → 分类 → 记录类型组织：目标是识别出的系统、探测器找到的目标、分析的文件或整个检材，按目标 ID 归并（较早的运行把系统记作 `system`、文件记作 `files`，与新运行归在同一目标下），分类取分析器的 `category`，每个记录类型节点对应发布它的运行，分页查询固定在这个运行上，翻页或导出期间不会混入新发布的结果。没有记录的类型只在运行留有告警时列出。

### 读取结果

已发布的运行不再改变，读取只需要检材的 `records.db`，不需要案件锁或检材本身；CLI 的 `results` 命令因此能在桌面或案件后端占用案件时读取（见 [CLI](CLI.md)）。读取契约（`core/analysis/results/result_read.rs`）：

- **寻址**：按记录类型读取一份检材的当前结果，可再按目标（`target.id`，整个检材为空串）、分析器（`插件/分析器` 或分析器 ID）缩小，或固定若干运行。`@<特征>` 读取实现该特征的全部记录类型，列为特征的角色，记录另带所属类型。
- **合并**：多个运行产出同一类型（每个目标一个，或多个分析器都产出它）时读作一张表：列取最新运行的结构，旧结构的字段按 id 与类型对应，对不上的字段读作空值。
- **分页**：键集游标，每页 1–500 条，超出范围报 `invalidInput`，不截断。游标带着首页解析出的运行与查询条件的摘要：所固定的运行被替换时以 `sourceChanged` 失败并指出现在的运行，换了查询条件的游标报 `invalidInput`。
- **页头**：列出参与读取的运行，各带分析器、插件版本、目标、条数、告警数、读不出的源字节与是否过期（它读过的上游运行已被替换，见[读取其他分析器的结果](#读取其他分析器的结果)）。
- **未产出**：声明了该类型、但没有记录的运行读作零条并带上这次运行；没有已发布的运行声明该类型时为未产出，CLI 报 `notFound` 并列出能产出它的分析器及其最近的任务。

## 画像事实与自动任务

画像事实（`timezone`、`hostname`、`users` 等）是记录类型 `profile.fact` 的记录，按目标保存；Rust SDK 的 `run.provide(key, value)` 写入它们。分析器用 `provides` 声明会发布的事实（同时产出 `profile.fact`），用 `requires` 声明自动运行前需要的事实：

- 检材上线时，为每个自动触发、无需事实的分析器建任务：检材目标一个，其他目标类型在每个适用的目标（识别出的系统、探测器找到的目标）上各一个；
- 任务成功后，等待它所发布事实的自动分析器在同一目标（或整个检材）上建任务；所需事实都要有成功的发布者；同一作业已有过任务时不再自动创建，自动链因此不会循环；
- 失败或取消不创建后续任务；文件目标只由用户发起。

运行开始时，`run.start` 的 `profile` 带上整个检材、所在系统（探测器找到的目标）与该目标已发布的事实，同名时越近的优先。

## 任务调度

调度器（`src-tauri/src/core/extensions/task_scheduler/`）把任务保存在案件台账 `case.db` 的 `task` 表中：

- **状态**：`created → queued → running → success | failed | cancel`，`offline` 为可恢复的中间态。任务不能暂停：取消即结束执行，重新分析从头开始。旧案件里处于 `pause` 的任务行可以开始（从头再跑）或取消。
- **作业唯一**：同一作业最多一个未结束的任务；`sched_task_create` 命中时返回已有任务（`created: false`）。整个检材的作业另有台账的部分唯一索引兜底。
- **批次**：`sched_task_batch_create` 为一个插件在一个目标上的分析器各建一个任务（不列出分析器时取适用于该目标、非内部的全部分析器；文件目标另按文件名筛选），参数带同一个批次号 `batch`。每个选项只交给声明了它的分析器，没有分析器声明的选项报错；全部校验通过才开始建任务。批次只用于分组：调度、发布与重跑仍按单个任务，一个分析器失败不影响其他分析器；已有未结束任务的作业沿用那个任务（和它原来的批次）。
- **并发**：派发循环按创建顺序领取 `created` 任务，排队与运行中的任务总数不超过 `LOVELYCARVE_TASK_MAX_RUNNING`（缺省 4，最多 32）；`depends_on` 中等待的任务未全部结束的任务暂不领取（见[读取其他分析器的结果](#读取其他分析器的结果)）。
- **取消与重启**：取消运行中的任务会撤销其令牌并结束它的插件进程，同插件的其他任务继续；被替代的执行迟到的结果被丢弃。终态任务重启时创建新任务（`info.parentTid` 指向原任务），离线任务重新排队。只有终态任务可以删除。
- **看门狗**：运行中的任务在更新超时（`LOVELYCARVE_TASK_UPDATE_TIMEOUT`，缺省 900 秒）内没有进度时判为失败（通知 `taskTimeout`）；插件进程消失超过离线超时（`LOVELYCARVE_TASK_OFFLINE_TIMEOUT`，缺省 60 秒）时判为离线（通知 `taskOffline`），自动任务重新排队、手动任务判失败。打开案件时，上次会话遗留的 `queued` / `running` 任务按同样规则处理。
- **收尾动作**：检材的全部任务结束后去抖 5 秒，发出 `allTasksFinished` 通知并执行 `task_followup.actions` 中的动作。
- **任务中心**：插件任务与内置任务一起由 `task_list` 列出（插件任务的 id 为 `plugin:<任务 id>`，条目带完整任务行），同一批次的任务折叠为一行，显示已结束数与总数；变更走 `task-entry` 事件：`{ kind: "changed", entry }`、`{ kind: "removed", id }` 或 `{ kind: "notice", notice }`；`task_cancel` 也接受 `plugin:<任务 id>`。

任务行的 `params` 是作业目标与选项（`nodeId` / `fileName`，`systemId` 存系统或探测器目标的 ID、`targetLabel`，`options`，`batch`），`result` 是摘要、记录数、时间点数、告警数、读不出的源字节数与运行 ID。

## 进程边界与资源限制

`lc-plugin-host` 以清空的环境变量启动（只保留定位系统库与临时目录所需的少数变量），Windows 上不带控制台窗口，并加入 Job Object：关闭即终止、单进程、描述声明的内存上限。所有平台都有 kill-on-drop、RPC / 帧 / 并发上限、超时、句柄归属与读取范围检查。非 Windows 构建尚无原生的进程树或内存沙箱，不受信任的插件应部署在操作系统沙箱中。

句柄（文件、视图、租约、查找游标）属于发起的运行；运行结束、任务取消、插件重启或检材卸载时全部失效。

## Rust SDK

`plugins/sdk`（crate `lovelycarve-plugin`，0.4）实现 ABI 与协议，`plugins/sdk-derive` 提供 `#[derive(Record)]`：

```rust
use lovelycarve_plugin::{export_plugin, Analyzer, Plugin, Record, Result, Run, Timestamp};

#[derive(Record)]
#[record(id = "demo.user", label = "用户", title = "{name}", icon = "icons/user.svg")]
struct User {
    #[field(label = "用户名", key)]
    name: String,
    #[field(label = "UID")]
    uid: i64,
    #[field(label = "最后登录", timeline = "login")]
    last_login: Option<Timestamp>,
}

fn users(run: &Run) -> Result<()> {
    let view = run.require_view()?;
    if let Some(passwd) = view.open("etc/passwd")? {
        for (index, line) in passwd.read_lines(1 << 20)?.iter().enumerate() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() < 7 {
                run.warn_file(&passwd, "MALFORMED_LINE", format!("第 {} 行字段不足", index + 1))?;
                continue;
            }
            run.record(&User { name: fields[0].to_owned(), uid: fields[2].parse().unwrap_or(-1), last_login: None })
                .from(&passwd)
                .note(format!("第 {} 行", index + 1))
                .emit()?;
        }
    }
    if let Some(hostname) = view.read_text("etc/hostname", 256)? {
        run.provide("hostname", hostname.trim())?;
    }
    Ok(())
}

fn plugin() -> Plugin {
    Plugin::new("org.example.demo")
        .name("示例插件")
        .description("示例系统的用户与登录记录")
        .publisher("Example Labs")
        .icon(include_str!("../icons/plugin.svg"))
        .analyzer(
            Analyzer::new("users", users)
                .label("用户列表")
                .target("os.linux")
                .category("baseinfo")
                .emits::<User>()
                .provides(["hostname"]),
        )
}

export_plugin!(plugin);
```

- `Plugin`：`new(id)`、`name`、`description`、`publisher`、`memory`、`permission`、`requires_host`、`icon`（必填）、`analyzer`、`detector`（`Detector::new(kind).on(…).roots([…]).marker(…).label(…)`，见[探测器](#探测器)）、`filesystem`；`record` / `schema` 注册没有分析器用 `emits` 带出的类型（运行时才知道列的结构用 `DynamicRecord` 与 `Plugin::schema`）。版本与许可证由 `export_plugin!` 从插件 crate 的 `Cargo.toml` 读取。
- `Analyzer::new(id, code)`：`label`、`target`（必填）、`category`、`automatic`、`emits::<R>()`（声明产出的类型并注册结构）/ `emits_type`（已注册在插件上的结构）、`provides` / `requires`、`inputs`、`extensions` / `mime_types`、`internal`、`multiple_instances`、`option(AnalyzerOption::multi|choice|flag|text(id, label).with_choice(id, label).default_value(…))`。每个分析器至少产出一种声明的类型；`Run` 只接受声明过的类型。
- `#[record(id, label, title?, category?, icon?, group?, deleted?, messages(...)?)]`（`icon` 必填，路径相对 crate 根目录）；`#[field(label, key, hidden, timeline = "…", kind = "…", choices = "…", rename = "…", skip)]`（`key` 字段组成记录身份，`hidden` 字段默认不进表格，见[记录结构](#记录结构)）；字段类型由 Rust 类型推断（`String`、整数、浮点、`bool`、`Timestamp`、`Vec<String>`、`Json`，`Option<_>` 表示可缺失），`kind` 可在同一表示下选更具体的类型（`size`、`duration`、`path`、`hash`、`ip`、`enum`）；枚举取值写成 `kind = "enum", choices = "success=成功,failure=失败"`。
- `Run`：`target`（类型、ID、显示名、所在系统与目录）、`target_path`（目标目录下的相对路径）、`view` / `require_view`、`system`、`inputs`、`options`（`list`、`wants`、`flag`、`text`）、`profile`（`timezone`、`hostname`）、`record` / `emit` / `emit_from`、`provide`、`warn` / `warn_file`、`progress`、`set_summary`、`check_cancelled`、`log`。记录在 SDK 中按结构校验后成批发送。
- `View`：`stat`、`exists`、`is_file`、`is_dir`、`list`（自动分页）、`open`、`file`（不打开文件，得到 `file` 字段的值）、`read` / `read_text` / `read_lines`、`find`（最多 4096 条结果）、`source`。
- `FileRef`：`read_at`、`read_all`、`read_text`、`read_lines`、`readv`、`reader`（`Read + Seek`）、`materialize`、`source` / `source_at`。
- `Timestamp`：`from_unix`、`from_unix_millis`、`from_unix_nanos`、`with_offset`、`local`（时区未知的本地时间）、`parse`，`seconds_until` 给出到另一个时间的秒数。`TimeConversion::MacAbsolute.read(数字)` 把计数读作时间，单位同声明式插件包的 `convert`。
- 结构化字段：`RecordRef`（`key` / `and` / `keys`）、`FileLocation`（`new`、`of(&FileRef)`、`range`、`mime`）、`Blob`（`Run::blob(mime, &bytes)` 上传，被拒收时为 `None`）、`Geo`、`Url`，`Option<_>` 表示可缺失。
- 读取：`#[derive(Reads)]` 描述读到的记录（`#[reads(type = "demo.user")]` 或 `#[reads(trait = "account")]`，`#[read(kind = "…", rename = "…")]`），`Analyzer::reads(Reads::of::<T>().optional().across_evidence().provided_by(id, 版本))` 声明，运行中 `run.read::<T>()?` 逐条读出（自动翻页，`Upstream<T>` 带记录 ID、运行与来源）。
- 宿主服务：`Plugin::uses("sqlite@1")` 声明；`View::sqlite(path)` / `FileRef::sqlite()`（`sqlite_with_key` 用于 SQLCipher）得到 `Sqlite`，`query(sql, params)` 逐行迭代、`columns(table)` 列出表的列、`deleted(table)` 恢复已删除记录，`SqliteRow::read(列名)` / `time(列名, 单位)` 对缺失的列与类型不符的值给出 `None`；`View::text` / `FileRef::text(encoding)` 得到逐行的 `TextReader`；`plist` 得到 `Plist`（`unarchive` 还原 `NSKeyedArchiver` 归档；特性 `plist` 的 `lovelycarve_plugin::plist` 用同样的规则解析数据库字段里的属性列表），`registry` 得到 `Registry`（`root`、`key(path)`）。
- 测试：feature `testing` 的 `Harness` 通过真实的 C ABI 入口扮演宿主，在本地目录上运行分析器（`Fixture::system`、`Fixture::evidence`、`Fixture::files`，`fixture.target(kind, 目录)` 是在其中找到的目标），`Harness::detect` 按宿主的规则在夹具上运行插件的探测器：按宿主的规则校验描述，解析分析器声明的输入，每条记录都必须是分析器声明的类型并符合结构。`harness.upstream(&产出方, &产出方的运行)` 把另一次测试运行的记录交给读取方，SQLite、文本与属性列表服务在本地夹具上照宿主的方式应答（注册表服务只在宿主中提供），`TestRun::blobs` 是运行上传的字节。`TestRun::snapshot()` 把一次运行的摘要、告警和按输出顺序排列的全部记录（标题、严重度、各字段值与来源，不含进度和夹具的节点 ID）写成稳定的文本，配合 `insta::assert_snapshot!` 做快照测试：插件输出的任何变化都以快照差异的形式出现，确认后用 `cargo insta review` 或 `INSTA_UPDATE=always` 更新。

插件 crate 是 `cdylib`；构建把库以平台文件名复制到 crate 目录，`library` 取 `[lib] name`。SDK 的特性 `declarative` 提供声明式插件包的读取与执行（`lovelycarve_plugin::declarative`），插件库本身用不到它。插件代码在宿主工作线程上运行，可以阻塞；宿主取消运行后，所有宿主调用返回 `CANCELLED`，纯计算循环应轮询 `check_cancelled()`。

## 声明式插件包

“打开一个库、跑一条查询、把列映射成字段”这类分析器不需要代码：插件包用一份 `package.toml` 描述，构建把它转成同样的 `plugin.json`，包里没有库文件。程序自带的通用执行库（`lovelycarve_declarative`，与 `lc-plugin-host` 放在一起）在插件进程里解释执行它：宿主启动 `lc-plugin-host --library <执行库>`，并在环境变量 `LOVELYCARVE_PLUGIN_PACKAGE` 中给出插件包目录，执行库读取其中的 `plugin.json`，把每个引擎变成分析器的代码。握手、视图、输入、暂存、发布与运行审计与插件库完全相同，宿主侧没有第二条执行路径。一个声明式插件包适用于全部平台，查询与规则对审查者可见。

```toml
id = "org.example.chrome"
name = "Chrome"
version = "1.0.0"
icon = "icons/plugin.svg"

[[detector]]
kind = "app.chrome"
on = "os.windows"
roots = ["Users/*/AppData/Local/Google/Chrome/User Data/*"]
marker = "History"
label = "Chrome {1}/{2}"

[[record]]
id = "chrome.visit"
label = "浏览记录"
icon = "icons/visit.svg"
web_visit = { url = "url", title = "title", time = "time" }
fields = [
  { id = "url",   label = "网址",     kind = "url",       key = true },
  { id = "title", label = "标题",     kind = "text" },
  { id = "time",  label = "访问时间", kind = "timestamp", timeline = "visited" },
]

[[analyzer]]
id = "history"
label = "浏览记录"
target = "app.chrome"
emits = "chrome.visit"

[analyzer.sqlite]
file = "History"
query = "SELECT u.url, u.title, v.visit_time AS time FROM visits v JOIN urls u ON u.id = v.url"
convert = { time = "webkit" }
```

- **包**：`id`、`name`、`version`、`icon` 必填，`description`、`publisher`、`license`、`memory`、`requires.host` 可选，含义同 `plugin.json`。图标是包内的 SVG 文件，构建时内联进 `plugin.json`。`[[detector]]` 是[探测器](#探测器)（`marker` 可写一个或一组）；`[[record]]` 是[记录结构](#记录结构)，`id` 为记录类型，`fields` 同 `plugin.json`，`properties`、`messages`、`media`、`group`、`deleted` 与 `account`、`contact`、`location`、`web_visit`、`call` 特征表同原生写法。
- **分析器**：`id`、`label`、`target`、`emits`（一种记录类型）必填，`category`、`automatic`、`requires`、`internal`、`single_instance` 可选；不能是 `file` 目标，不提供画像事实，不读取其他分析器的记录，没有选项。每个分析器有且只有一个引擎表，引擎的 `file`（一个模式或一组）就是分析器的 `inputs`，由宿主在目标下解析，按路径顺序逐个处理。
- **引擎**：

| 引擎 | 键 | 一条记录 | 服务 |
| --- | --- | --- | --- |
| `sqlite` | `query`（只读语句） | 查询结果的一行；字段取同名列（大小写不敏感），可用 `AS` 改名 | `sqlite@1`（WAL 中的行可见） |
| `lines` | `pattern`（正则，用 `^` / `$` 锚定整行）、`skip`（跳过的行，如注释）、`encoding`（缺省自动检测）、`source`（`line` 缺省：来源注明“第 N 行”；`file`：只记文件） | 匹配 `pattern` 的一行；字段取同名的命名分组，或在 `fields` 中写分组序号 | `text@1` |
| `keyvalue` | `format`（`keyvalue` 缺省：整个文件一条记录；`ini`：每个 `[节]` 一条，字段 `from = "@section"` 取节名）、`separator`（缺省 `=`）、`encoding` | 一个文件或一个节；`#` / `;` 开头的行是注释，值去掉一对外围引号，同名键后者为准 | `text@1` |

- **字段规则**：`fields` 把字段映射到列、分组或键：`gid = 2`、`name = "NAME"`，或完整写法 `members = { from = 3, collapse = true, max = 200, default = "无" }`——`collapse` 把连续空白合成一个空格并去掉两端，`max` 截到这么多字符（最后一个为省略号），`default` 代替缺失或空白的值。`convert` 把数字读作时间（UTC）：`unix`（秒）、`unix_ms`（毫秒）、`unix_us`（微秒）、`unix_ns`（纳秒）、`webkit`（自 1601 年起的微秒）、`filetime`（自 1601 年起的 100 纳秒）、`mac_absolute`（自 2001 年起的秒）、`mac_absolute_ns`（自 2001 年起的纳秒）；0 和苹果系统表示“永不”的 4001 年 1 月 1 日读作空。没有 `convert` 的时间字段读 RFC 3339 或本地时间文本。
- **取值**：空白读作空；文本类字段保留原文，整数、浮点、大小、时长与布尔（`1`/`0`、`true`/`false`、`yes`/`no`）按字段类型解析，不符合字段类型的值（不是数字、不在枚举里、没有 scheme 的网址）读作空而不使记录失败；全部为空的记录不发出。引擎只填文本、数字、布尔、时间与 `path`、`hash`、`ip`、`enum`、`url` 字段，记录类型不能有其他类型的字段。读不出的输入（不是 SQLite 数据库、无法解码）记一条告警 `INPUT_UNREADABLE`，运行继续。
- **构建**：`lc-plugin-host --declare <插件包目录>` 校验 `package.toml`（引擎规则、分组序号与字段类型）并打印 `plugin.json`；`just build-plugins` 为工作区里每个带 `package.toml` 的目录（成员或成员下的 `examples/*`）写出它，并把执行库放在 `lc-plugin-host` 旁边。引擎用到的服务自动写进 `requires.services`。
- **编写**：`lovelycarve-cli analyze try <插件包目录> <分析器> [--target 目标ID]` 在临时案件中运行一个分析器并打印记录，不建任务、不留结果；目录可以只有 `package.toml`。
- **不覆盖**：读取其他分析器的记录、自定义二进制格式与解密，这些用插件库。

`plugins/declarative/examples/linux-groups` 用声明式插件包重写了 `linuxinfo` 的 `groups` 分析器，`linuxinfo` 的测试在同一份夹具上比较两者，记录与来源逐条相同。

## 插件市场

插件市场是一份 `index-v2.json` 索引（格式 2），列出可安装的插件、版本和每个平台的 `.lcpkg`；没有库文件的声明式插件包以平台 `any` 列出一次，任何平台都可安装。LovelyCarve 只读取[插件发布页](https://lovelyteams.github.io/LovelyCarve-Plugin-Site/)的官方索引 `https://lovelyteams.github.io/LovelyCarve-Plugin-Site/index-v2.json`：不能添加其他索引源，也没有镜像或回退。发布页上的 `index.json`（格式 1）留给 SDK 0.4 之前的客户端，保持不变。插件包的完整性依赖索引列出的 SHA-256。读到的索引在进程内缓存 10 分钟，刷新时或要安装的版本不在缓存的索引中时重新读取。

发布页通过 `lovelycarve://install-plugin?id=<插件 ID>&version=<语义化版本>` 打开桌面安装流程。LovelyCarve 用官方索引解析当前平台的包、校验并检视，确认后安装。链接只传插件 ID 和版本。

```json
{
  "format": 2,
  "title": "实验室插件",
  "description": "可选",
  "packages": [{
    "id": "org.example.demo",
    "name": "示例插件",
    "description": "示例系统的用户与登录记录",
    "publisher": "Example Labs",
    "license": "MIT",
    "locales": { "en": { "plugin.name": "Demo", "plugin.description": "Users and logins of the example system" } },
    "versions": [{
      "version": "1.2.0",
      "published": "2026-11-25T08:00:00Z",
      "permissions": ["file_materialize"],
      "packages": [{
        "platform": "windows-x86_64",
        "url": "org.example.demo-1.2.0-windows-x86_64.lcpkg",
        "size": 1048576,
        "sha256": "<64 位小写十六进制>"
      }]
    }]
  }]
}
```

读取规则是严格的：`format` 必须为 `2`，任何未知成员或违反下列规则的值都使整份索引被拒绝，错误指出出问题的成员（如 `packages[3].versions[0].packages[1].sha256`）。

- `title` 与各插件的 `name` 是 1–256 个字符的一行文本；`description` 最多 1024 个字符，`publisher` / `license` 最多 128 个字符；`locales` 只能有 `plugin.name` 和 `plugin.description`。
- 插件 `id` 遵循包描述的规则且在索引中唯一；每个插件 1–256 个版本，`version` 是语义化版本且不重复，`published` 是 RFC 3339 时间。
- 每个版本 1–16 个平台的插件包，`platform` 形如 `<系统>-<架构>`（Rust 的命名：`windows-x86_64`、`linux-aarch64`、`macos-aarch64`），或为 `any`，且不重复；`size` 为 1 字节到 2 GiB；`sha256` 为 64 位小写十六进制。
- `url` 是相对索引所在目录、只用 `/` 分隔且不离开该目录的路径，或绝对 `https://` URL（不带凭据与片段）。

清单把每个插件与已安装版本比较：安装取当前平台可安装的最高正式版，没有正式版时取最高预发布版；状态为未安装、已安装、可更新、已安装更新版本、内置（不能替换）或当前平台不可用。安装一个版本时，宿主把插件包下载到用户数据目录的 `plugin-market/downloads/<SHA-256>.lcpkg`，大小或 SHA-256 与索引不符时丢弃；然后按[安装与卸载](#安装与卸载)检视它，插件包的 ID 与版本必须与索引列出的一致。用户在检视结果上确认后才安装，安装或放弃后删除下载；中断留下的下载满一天后于下次启动时删除。索引的名称、说明与权限是发布者的声明，实际安装的内容以插件包自己的 `plugin.json` 为准。

`plugin market index <目录> --title <标题>`（或 `just market-index [目录] [标题]`）为目录中的 `.lcpkg` 写出 `index-v2.json`：每个插件包按安装时的规则读取 `plugin.json` 与语言包（不运行其中代码），从库文件头（PE、ELF、Mach-O）判断平台（声明式插件包为 `any`），SDK 0.4 之前的插件包（只有 `plugin.toml`）跳过并在结果的 `legacy` 中列出，同一插件的多个插件包成为多个版本，名称与说明取最高版本；同一版本同一平台只能有一个插件包。已有 `index-v2.json` 中 SHA-256 相同的插件包保留原发布时间，目录不变时输出不变。插件发布页用它为 `plugin-site/docs/` 写出官方索引（见[开发](DEVELOPMENT.md)）。

带库文件的插件包按平台分别构建：`just pack-plugins` 在构建它的平台上为每个工作区插件生成 `<插件 ID>-<版本>-<平台>.lcpkg`，平台按上面的规则从库文件头读出，与 `plugin market index` 为它列出的平台相同。`v*` 标签的发布工作流在 Windows x64 / ARM64、macOS Apple Silicon / Intel 与 Linux x64 / ARM64 上各打一份，随其他产物上传到 GitHub Release，并用 Linux x64 的 CLI 对全部插件包运行一次 `plugin market index`，检查每个插件的每个版本都列出这六个平台、各自指向为该平台命名的文件，并检查同一版本各平台的插件包除库文件与 `build.json` 外逐字节相同（`plugin.json` 及其描述哈希、说明、许可文本与语言包）。这些插件包放进 `plugin-site/docs/` 并重新生成索引后，官方索引为每个平台列出它们。

## 应用接口

| 命令 | CLI | 用途 |
| --- | --- | --- |
| `plugin_list` | `plugin ls` | 插件包、说明、发布者、许可证、分析器（目标、产出与读取的记录类型、不可用的原因）、依赖的插件包与是否满足、宿主服务、记录类型、语言包、加载失败的包与安装目录 |
| `plugin_inspect` | `plugin inspect` | 检视 `.lcpkg`：标识、声明、摘要与已安装版本的关系，不安装 |
| `plugin_install` / `plugin_uninstall` | `plugin install` / `plugin rm` | 安装检视过的 `.lcpkg`（带它的 SHA-256；CLI 内部先检视）、卸载已安装的插件包 |
| `plugin_readme` | `plugin readme` | 插件包的 `README.md` |
| `plugin_market_list` | `plugin market ls` | 官方索引的插件、版本与安装状态 |
| `plugin_market_download` / `plugin_market_release` | `plugin market install` | 从官方索引下载并校验、检视一个版本；安装后或放弃时删除下载 |
| `plugin_market_index` | `plugin market index` | 为目录中的 `.lcpkg` 生成 `index-v2.json` |
| `sched_task_functions`、`sched_targets_list` | `analyze ls` | 可调度的分析器（目标、产出的记录类型、选项与画像事实），以及检材上的目标：识别出的系统及其挂载、探测器找到的目标 |
| `sched_task_create` / `sched_task_batch_create` | `analyze run` | 创建一个插件任务 / 为一个插件在一个目标上的分析器建一批任务 |
| — | `analyze try` | 在临时案件中运行插件包目录（已安装与否均可）的一个分析器并返回记录，不留下任务与结果 |
| `sched_task_restart` / `sched_task_remove` | `tasks restart` / `tasks rm` | 重新运行、删除插件任务及其结果 |
| `task_list` / `task_status` / `task_cancel` | `tasks ls` / `show` / `cancel` | 任务中心：插件任务与内置任务的统一列表 |
| `analysis_result_tree`、`analysis_records_page`、`analysis_record_values`、`analysis_record_detail`、`analysis_run_get` | `results ls`、`results rows` / `results export`、`results facets`、`results show`、`results run` | 结果树、按列排序、检索与按值筛选的分页记录、一列的去重值、记录详情、运行审计（含读过的上游运行与是否过期） |
| `analysis_record_blob` | `results export --media` | 一条记录 `blob` 字段的字节 |

CLI 的 `results` 命令（`import` 除外）不经这些接口：一次性进程直接按[读取契约](#读取结果)读 `case.db` 与 `records.db`；`results schema` 列出一种记录类型的字段与类型。没有专门命令的调度接口（如 `sched_task_start`）经 `lovelycarve-cli rpc <命令名>` 调用。

前端经 `src/lib/ipc/plugins.ts`、`pluginMarket.ts`、`tasks.ts`、`taskRuntime.ts`、`analysisResults.ts` 调用。界面：「设置 → 插件」检视后安装、卸载并查看插件包与说明文档；「设置 → 插件市场」浏览官方索引并安装插件；任务中心的「快速分析」按所选系统列出适用于它、在它里面与整个检材里找到的目标的分析器以及检材级分析器，为每个插件在每个目标上建一批任务；文件列表右键「插件分析任务…」运行文件级分析器（有选项时先填写）；「分析结果」按检材、目标与分类列出记录类型，表格列与排序来自记录结构，运行信息显示审计。

## 旧版本数据

- SDK 0.3 及更早构建的插件包（`plugin.toml` 与 `schema.json`）不再加载，需用 SDK 0.4 重新构建；文件系统插件（冻结的 `fs.*` 方法）已移除，声明了 `filesystems` 的 `plugin.json` 不再加载。
- 这些插件写进 `records.db` 的运行照常读取：结果树按它们的目标与分类列出，`results` 命令按记录类型读取。它们的作业与新版分析器不同，重新分析不会替换它们；删除旧任务即删除它的结果。
- 旧案件中 v1 插件写进检材 `analysis.db` 的结果在结果树中以“旧版”标记只读展示：没有字段类型、排序只按文本、来源取自旧的 `source.*` 属性，也没有运行审计。新运行一律写入 `records.db`，旧结果不迁移、不改写。
- 旧任务行中的平台与子项参数在读取时忽略；旧结果的 `artifactCount` 读作记录数。

## 工作区插件

`plugins/` 是独立的 Cargo 工作区（Git 子模块）：`sdk`、`sdk-derive`、`host`（`lc-plugin-host`）、`declarative`（声明式插件包的通用执行库，示例在 `declarative/examples/`）与 `linuxinfo`（随安装包附带的 Linux 系统分析，见 [LINUXINFO.md](LINUXINFO.md)）。

- `just build-plugins [--release]`：构建工作区，把各插件库（`[lib]` 为 `cdylib` 的成员，执行库除外）复制到其 crate 目录并写出 `plugin.json`，为每个声明式插件包写出 `plugin.json`；`--plugin <目录>` 只构建一个插件库（沿用已构建的加载器）。
- `just pack-plugins`：构建发布版插件，为每个工作区插件生成本平台可安装的 `.lcpkg`（含说明、许可证、构建信息与 SHA-256 校验），输出为 `dist-pack/plugins/<插件 ID>-<版本>-<平台>.lcpkg`（平台取自库文件头，见[插件市场](#插件市场)）。
- `just market-index [目录] [标题]`：为目录（缺省 `dist-pack/plugins/`）中的 `.lcpkg` 写出插件市场的 `index-v2.json`（见[插件市场](#插件市场)）。
- `just test-plugins`、`just clippy-plugins`：测试与检查工作区。
- `just run-example probe_plugin <镜像路径> <插件 ID> <分析器>[,<分析器>…]|'*' <输出 JSON> [--target <目标 ID> | --file <卷键> <路径>]`：先打印检材上的目标（识别出的系统与探测器找到的目标），再在一个临时案件中为每个分析器走完整的任务流程（加载器、视图、输入、`records.db`），`*` 为插件适用于该检材的全部分析器；不给 `--target` 时，目标分析器在第一个适用的目标上运行；输出已发布的记录与每个运行的审计。
- `just run-example probe_evidence_path <镜像路径> <卷键> <路径>...`：以插件看到的检材视图读取路径。

可选的真实镜像测试：设置 `LOVELYCARVE_TEST_LINUX_IMAGE` 指向本地 Linux 镜像并运行 `just build-plugins` 后，执行 `just test linuxinfo_analyzes_every_linux_system_of_a_real_image -- --ignored --nocapture`；设置 `LOVELYCARVE_TEST_LCPKG` 指向 `just pack-plugins` 生成的插件包后，执行 `just test built_package_installs_and_starts` 检查它能否安装与启动；设置 `LOVELYCARVE_TEST_MARKET` 指向带 `index-v2.json` 的市场目录（如 `plugin-site/docs`）后，执行 `just test linuxinfo_installs_from_the_index` 检查 linuxinfo 能否从索引安装并启动。私有检材与生成的结果不进入版本库。
