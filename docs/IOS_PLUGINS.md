# iOS 分析插件

十个插件解析 iPhone 与 iPad 的数据，各自安装、运行与更新。源码在 [LovelyCarve-Plugins](https://github.com/LovelyTeams/LovelyCarve-Plugins) 子模块的 `plugins/ios*`，共用的读取代码在 `plugins/ios`（crate `lovelycarve-ios`）。

| 插件 | ID | 内容 |
| --- | --- | --- |
| iOS设备信息 | `org.lovelycarve.iosdevice` | 设备、账号与密码、SIM 卡、应用与权限、配置描述文件、Wi-Fi、蓝牙、流量与配对电脑 |
| iOS通讯 | `org.lovelycarve.ioscomms` | 短信、草稿与删除痕迹、通话、语音信箱、联系人与邮件，备忘录、日历与提醒事项 |
| iOS聊天应用 | `org.lovelycarve.iosapps` | 微信、WhatsApp、Telegram 等 48 个聊天与社交应用的消息、联系人、群组、通话与账号 |
| iOS浏览器 | `org.lovelycarve.iosweb` | Safari、Chrome 等浏览器的记录、保存的登录与表单，各应用的 Cookie、网络缓存与加载过的网站 |
| iOS照片 | `org.lovelycarve.iosphotos` | 照片、视频、相簿与人物，语音备忘录 |
| iOS使用痕迹 | `org.lovelycarve.iosactivity` | 应用使用与安装、屏幕使用时间、设备状态、媒体播放、联系人往来、通知，系统留存的信息、邮件与备忘录，应用内活动与操作记录、快捷指令、闹钟与键盘学习的词 |
| iOS位置 | `org.lovelycarve.ioslocation` | 到访地点、位置轨迹、停车位置、「查找」中的设备与物品、地图记录、附近基站与 Wi-Fi |
| iOS健康与生活 | `org.lovelycarve.ioslife` | 健康数据、睡眠、运动、医疗急救卡、钱包、音乐与播客 |
| iOS云盘 | `org.lovelycarve.iosfiles` | iCloud 云盘、百度网盘、Google 云端硬盘、OneDrive 与 Box 中的文件 |
| iOS系统日志 | `org.lovelycarve.ioslogs` | 电量日志、安装与卸载日志、诊断报告、关机记录与文件变动 |

## 安装

安装包不附带这些插件。在「设置 → 插件」的插件市场安装，或安装 `just pack-plugins` 生成的 `.lcpkg`（`dist-pack/plugins/<插件 ID>-<版本>-<平台>.lcpkg`）；命令行用 `plugin install`。开发环境中 `just build-plugins` 构建后即可使用。

## 检材

分析器的目标是 `os.ios`：每个识别出的 iOS 系统各运行一次。在目标检材的「任务中心 → 快速分析」中选择系统和插件；命令行用 `analyze run org.lovelycarve.ioscomms --target <系统 ID>`（`analyze ls` 列出目标）。可以分析的检材：

- 全文件系统提取：文件夹、ZIP 或 TAR，系统卷与数据卷在同一目录树或各在一个目录中均可；
- 只有数据卷的提取（`private/var` 或其中的内容）；
- iTunes / Finder 本地备份，加密备份先解锁（见 [iOS 备份](IOS_BACKUPS.md)）；
- 挂载了 iOS 卷的磁盘镜像。

数据卷在分析视图中总是位于 `private/var`，备份的各个域位于设备上对应的目录，分析器不区分检材的来源。本地备份不包含 knowledgeC、Biome、邮件与定位缓存等数据，对应的分析器没有结果。

提取工具导出的钥匙串（检材中的 `extra/KeychainDump/backup_keychain_v2.plist`）用于列出密码和打开加密的应用数据库。

## 分析范围

来源路径相对 `private/var`；`<应用>` 为 `mobile/Containers/Data/Application/*`，`<共享>` 为 `mobile/Containers/Shared/AppGroup/*`。

### iOS设备信息

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `device` 设备信息 | `ios.device_info` | `SystemVersion.plist`、Lockdown、CommCenter、网络设置、定位服务，备份的 `Info.plist` |
| `history` 系统更新与抹掉 | `ios.system_event` | `installHistory.db`、`root/.obliterated` |
| `accounts` 账号 | `ios.account` | `Accounts3.sqlite` |
| `devices` Apple 账户设备 | `ios.account_device` | `com.apple.akd/devicelist.db` |
| `sim` SIM 卡 | `ios.sim` | `CellularUsage.db` |
| `apps` 安装的应用 | `ios.app` | `applicationState.db`、各应用的 `iTunesMetadata.plist` 与 `Info.plist` |
| `permissions` 应用权限 | `ios.permission` | `TCC.db` |
| `credentials` 钥匙串密码 | `ios.credential` | 提取工具导出的钥匙串 |
| `profiles` 配置描述文件 | `ios.profile` | `ConfigurationProfiles` |
| `wifi` Wi-Fi 网络 | `ios.wifi`、`ios.wifi_access_point` | `com.apple.wifi*.plist` |
| `bluetooth` 蓝牙设备 | `ios.bluetooth` | `com.apple.MobileBluetooth.*` |
| `leases` IP 地址租约 | `ios.ip_lease` | `db/dhcpclient/leases` |
| `usage` 应用流量 | `ios.data_usage` | `DataUsage.sqlite` |
| `pairings` 配对的电脑 | `ios.pairing` | Lockdown 配对记录 |

`device` 把主机名与时区作为画像事实发布。

### iOS通讯

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `messages` 短信 | `ios.message`、`ios.message_version` | `sms.db`：短信、彩信、RCS 与 iMessage，表态、回复、编辑前的内容、撤回，以及「最近删除」中的消息 |
| `drafts` 短信草稿 | `ios.draft` | `SMS/Drafts` 中没有发出的内容 |
| `gaps` 短信删除痕迹 | `ios.message_gap` | `sms.db` 中缺失的短信编号，及其前后短信的时间 |
| `lookups` 查询过的地址 | `ios.address_lookup` | `idstatuscache.plist`：发信息或通话前查询过是否可用 iMessage、FaceTime 的号码与邮箱 |
| `calls` 通话记录 | `ios.call` | `CallHistory.storedata`（iOS 7 及以前为 `call_history.db`），还没有写入数据库的通话 |
| `voicemail` 语音信箱 | `ios.voicemail` | `voicemail.db`、录音与转写 |
| `contacts` 联系人 | `ios.contact` | `AddressBook.sqlitedb`、`AddressBookImages.sqlitedb` |
| `blocked` 屏蔽的联系人 | `ios.blocked` | `com.apple.cmfsyncagent.plist` |
| `mail` 邮件 | `ios.mail` | `Envelope Index`、`Protected Index`，索引没有列出的 `.emlx` |
| `notes` 备忘录 | `ios.note`、`ios.note_attachment` | `<共享>/NoteStore.sqlite` |
| `calendar` 日历 | `ios.event` | `Calendar.sqlitedb` |
| `reminders` 提醒事项 | `ios.reminder` | `<共享>/Container_v1/Stores` |

短信与通话中的号码按通讯录标出姓名；号码有无国家码、空格或括号都能对上。

### iOS聊天应用

每个应用一个分析器，结果按应用分类。各应用的记录类型相同：消息 `app.message`、联系人 `app.contact`、群组 `app.group`、通话 `app.call`、本机账号 `app.account`。

| 分析器 | 来源 |
| --- | --- |
| `wechat` 微信 | `<应用>/Documents/<账号>/DB`：`MM.sqlite`、`message_*.sqlite`、`WCDB_Contact.sqlite`，图片、语音、视频与文件 |
| `whatsapp` WhatsApp | `<共享>` 中的 `ChatStorage.sqlite`、`ContactsV2.sqlite`、`CallHistory.sqlite` |
| `telegram` Telegram | `telegram-data/account-*/postbox` |
| `potato` Potato Chat | `tgdata.db`、`shareDialogList.db` |
| `messenger` Messenger | `lightspeed-userDatabases`、`FBMessagingMailboxCaskStore` |
| `instagram` Instagram | `DirectSQLiteDatabase` |
| `twitter` X（Twitter） | 私信缓存 `com.atebits.tweetie.direct-message.cache` |
| `line` LINE | `PrivateStore` 中的 `Line.sqlite`、`Contacts.sqlite` |
| `signal` Signal、`session` Session、`simplex` SimpleX | 加密的数据库，需要提取工具导出的钥匙串 |
| `snapchat` Snapchat | `arroyo.db`、`primary.docobjects` |
| `discord` Discord | `kv-storage` |
| `tiktok` 抖音与 TikTok | `ChatFiles`、`AwemeIM.db` |
| `kakaotalk` KakaoTalk | `Talk.sqlite`、`Message.sqlite`（正文解密） |
| `viber`、`kik`、`imo`、`zalo`、`vk`、`odnoklassniki`、`threema`、`wire` | 各应用的 SQLite 数据库 |
| `teams`、`slack`、`zoom`、`google_chat`、`google_voice`、`google_duo`、`groupme`、`linkedin` | 同上 |
| `reddit`、`mastodon`、`truth_social`、`mewe`、`tinder`、`botim`、`zangi`、`teleguard`、`textnow`、`text_free`、`burner`、`mega`、`baidu` | 同上；`baidu` 为百度网盘与 TeraBox 中的会话 |
| `chatgpt`、`claude` | 与助手的对话 |
| `rongcloud` 融云 | 使用融云即时通讯服务的应用 |
| `coverme` CoverMe | `miliao.db`：短信的号码与时间、通话；短信正文加密 |

### iOS浏览器

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `history` 浏览记录 | `ios.web_visit` | Safari `History.db`（含各用户配置）、Chromium 系 `History`、Firefox `places.db`、DuckDuckGo，knowledgeC 与 Biome 中的 Safari 访问 |
| `searches` 搜索记录 | `ios.web_search` | Safari 最近搜索，浏览记录中的搜索结果页 |
| `bookmarks` 书签 | `ios.web_bookmark` | Safari、Chromium 系、Firefox，添加到主屏幕的网页 |
| `tabs` 标签页 | `ios.web_tab` | Safari 的 `BrowserState.db`、`SafariTabs.db` 与其他设备的 `CloudTabs.db` |
| `downloads` 下载记录 | `ios.web_download` | Safari、Chromium 系 |
| `logins` 保存的登录 | `ios.web_login` | Chromium 系 `Login Data` |
| `forms` 表单内容 | `ios.web_form` | Chromium 系 `Web Data` |
| `sites` 加载过的网站 | `ios.web_site` | 各应用 WebKit 的 `observations.db` |
| `cookies` Cookie | `ios.cookie` | 各应用的 `Cookies.binarycookies` |
| `cache` 网络缓存 | `ios.web_cache` | 各应用的 `Cache.db` |

系统另外保存约四周的 Safari 访问。Safari 的历史里已经没有的访问也会列出，来源指向 `knowledgeC.db` 或 Biome 日志。`sites` 列出网页从中加载过内容的网站，清除浏览记录后仍会保留。

### iOS照片

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `photos` 照片与视频 | `ios.photo` | `Photos.sqlite`，包括「与你共享」等附属图库 |
| `albums` 相簿 | `ios.album` | 同上 |
| `people` 照片中的人物 | `ios.photo_person` | 同上 |
| `recordings` 语音备忘录 | `ios.recording` | `CloudRecordings.db` |

「预览」是界面能直接显示的文件：照片为 HEIC，或者原件留在 iCloud 时，取设备上最大的缩略图；「原文件」始终指向原件。

### iOS使用痕迹

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `apps` 应用使用 | `ios.app_use` | knowledgeC、Biome |
| `installs` 应用安装记录 | `ios.install` | App Store 的 `storeSystem.db`，以及 `AMDSQLite.db` 中的安装与卸载，knowledgeC、Biome |
| `screentime` 屏幕使用时间 | `ios.screen_time` | `RMAdminStore-*.sqlite` |
| `states` 设备状态 | `ios.device_state` | knowledgeC、Biome |
| `playbacks` 媒体播放 | `ios.playback` | knowledgeC、Biome |
| `interactions` 联系人往来 | `ios.interaction` | `interactionC.db` |
| `notifications` 通知 | `ios.notification` | `UserNotifications`、knowledgeC、Biome：送达、打开与清除 |
| `kept` 系统留存内容 | `ios.kept` | Biome 为搜索与建议留存的信息、邮件与备忘录，原内容删除后可能仍在 |
| `activities` 应用内活动 | `ios.user_activity` | knowledgeC、Biome：应用报告的查看内容、网页与地点 |
| `intents` 应用意图 | `ios.intent` | knowledgeC、Biome：应用与 Siri 记录的发信息、通话、播放等操作及其对象 |
| `actions` 操作记录 | `ios.action` | Biome：截屏、输入、共享、删除照片、阅读信息、生物识别与密码验证、闹钟等 |
| `privacy` 隐私访问记录 | `ios.resource_access` | `PrivacyAccounting`：应用使用麦克风、相机、位置等的起止时间 |
| `shortcuts` 快捷指令 | `ios.shortcut`、`ios.shortcut_run` | `Shortcuts.sqlite` |
| `alarms` 闹钟 | `ios.alarm` | `com.apple.mobiletimerd.plist` |
| `recents` 最近使用的地址 | `ios.recent` | `Recents` |
| `replacements` 文本替换 | `ios.text_replacement` | `TextReplacements.db` |
| `searches` 系统搜索 | `ios.app_search` | 聚焦搜索、照片、音乐与设置中的搜索 |
| `words` 键盘学习的词 | `ios.typed_word` | `Keyboard/*-dynamic.lm`、Biome |

iOS 16 起，系统逐步改用 Biome 日志（SEGB 文件）记录原来写入 `knowledgeC.db` 的事件。两处都有的同一次应用使用只列一条。

### iOS位置

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `visits` 到访地点 | `ios.visit` | routined 的 `Cache.sqlite`、`Cloud-V2.sqlite`、`Local.sqlite`，Biome |
| `points` 位置轨迹 | `ios.location` | routined 的 `Cache.sqlite`，健康数据中的运动路线 |
| `cars` 停车位置 | `ios.parked_car` | routined 的 `Local.sqlite` |
| `find_my` 查找 | `ios.find_my` | 「查找」的缓存，较新的 iOS 会加密 |
| `maps` 地图记录 | `ios.map_place` | 地图的 `MapsSync_0.0.1`，天气应用的城市与最近所在城市 |
| `networks` 附近基站与 Wi-Fi | `ios.cell`、`ios.nearby_access_point` | 定位服务的 `cache_encryptedB.db` |
| `wifi` Wi-Fi 连接位置 | `ios.wifi_place` | `WiFiNetworkStoreModel.sqlite` |
| `clients` 使用定位的应用 | `ios.location_client` | 定位服务的 `clients.plist` |

`networks` 给出的是基站与接入点的位置，不是设备的位置；时间是系统取得该位置的时间。

### iOS健康与生活

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `health` 健康数据 | `ios.health_sample` | `healthdb_secure.sqlite`：步数、距离、楼层、心率、身高、体重、耳机音量与手腕温度 |
| `sleep` 睡眠 | `ios.sleep` | 同上 |
| `workouts` 运动记录 | `ios.workout` | 同上 |
| `medical` 医疗急救卡 | `ios.medical` | `MedicalIDData.archive` |
| `transactions` 钱包交易 | `ios.transaction` | `passes23.sqlite` |
| `passes` 卡券 | `ios.pass` | `Passes/Cards` |
| `library` 媒体资料库 | `ios.media_item` | `MediaLibrary.sqlitedb` |
| `podcasts` 播客 | `ios.podcast` | `<共享>` 中的 `MTLibrary.sqlite` |

### iOS云盘

`icloud`、`google_drive`、`onedrive`、`box` 与 `baidu`（百度网盘与 TeraBox）各列出账号在云盘中的文件（`ios.cloud_file`），包括没有下载到设备的文件；iCloud 云盘中已下载的文件可以直接打开。

### iOS系统日志

| 分析器 | 记录类型 | 来源 |
| --- | --- | --- |
| `power` 电量日志 | `ios.power_event`、`ios.power_use` | `CurrentPowerlog.PLSQL`：应用前后台、锁屏、手电筒、相机、音频输出与时区 |
| `installs` 安装日志 | `ios.install_event` | `mobile_installation.log`、`UninstalledApplications.plist` |
| `crashes` 诊断报告 | `ios.crash` | `CrashReporter` |
| `shutdowns` 关机记录 | `ios.shutdown` | `shutdown.log`，含延迟关机的程序 |
| `changes` 文件变动 | `ios.file_event` | 数据卷的 `.fseventsd` |

`changes` 记录哪些路径被创建、修改、移动和删除过。这种日志不保存时间，「不晚于」是日志文件写完的时间。

## 读取规则

- 每条记录带来源：数据库与行号、日志中的字节范围，或属性列表，可在界面中定位源文件。
- iOS 与应用的数据库结构随版本变化。当前版本没有的列读作空值，没有的关联表读作空表；整个文件读不出时记一条告警，其他来源照常分析。
- 数据库连同 `-wal` 一起读取。
- 没有时区的时间（全天日程、浮动时间、安装日志）作为本地时间保存，不进入全局时间线。
- 附件、照片与录音以检材中的位置引用，不复制到结果中；联系人头像等存在数据库里的图片随记录保存。

## 限制

- 短信编号的缺口说明这些短信曾经存在：除了由用户删除，也可能由系统按保留期限清理，或在多台设备同步时移除。
- 加锁的备忘录只有标题与时间，正文不解密。
- 邮件正文的各个部分存为单独文件时，记录只有索引中的摘要；「邮件文件」指向信头所在的 `.emlx`，正文文件在同一目录。
- 语音信箱的 AMR 录音、微信的 SILK 语音不能在界面中播放，可以导出。
- 低功耗蓝牙数据库中「最后出现」的计时起点未知，保留原始值。
- Signal、Session 与 SimpleX 的数据库只有在检材带有提取工具导出的钥匙串时才能读取，否则记一条告警。
- Chromium 系浏览器保存的密码由钥匙串中的密钥加密，只列出网站与用户名。
- 不读取统一日志（`tracev3`）、已压缩归档的电量日志，以及 sysdiagnose 压缩包中的内容。

## 开发与验证

`lovelycarve-ios` 提供按设备路径打开数据库与属性列表的 `Database` 与 `Dictionary`，以及钥匙串、Protocol Buffers、SEGB、typedstream 的读取和 knowledgeC / Biome 事件；特性 `testing` 的 `Device` 用文件、属性列表与 SQL 搭出一台设备来运行分析器。新插件放在 `plugins/ios<名称>`，加入工作区，并在 `scripts/pack-plugins.ts` 的 `GUIDES` 中登记说明文档。新的聊天应用在 `plugins/iosapps` 中加一个函数：查询把列命名为记录的字段名，`records::rows` 就能把每一行读成消息或联系人。

```text
just test-plugins
just clippy-plugins
just run-example probe_plugin <提取目录> org.lovelycarve.ioscomms '*' <结果.json>
```

每个插件对一台合成的设备运行全部分析器，与快照逐条比较。`corpus` 测试在 `LOVELYCARVE_IOS_CORPUS` 指定的目录上运行，其中每个子目录是一份提取：

```text
cargo test -p ioscomms-plugin -- --ignored --nocapture
```

结果写入该目录旁的 `found/<插件 ID>/`。
