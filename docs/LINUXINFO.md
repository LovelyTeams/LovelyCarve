# Linux 基本信息插件

`plugins/linuxinfo` 是随安装包附带的 Linux 分析插件，插件 ID 为 `org.lovelycarve.linuxinfo`，版本以 crate 的 `Cargo.toml` 为准（当前 `3.0.0`，SDK 0.4）。它在每个识别出的 Linux 系统上提供 14 个分析器，各自运行、发布与重跑。`plugins/sdk` 是 C ABI / LPP SDK，`plugins/host` 是进程隔离加载器，随 [LovelyCarve-Plugins](https://github.com/LovelyTeams/LovelyCarve-Plugins) 子模块提供。

## 构建与部署

```text
just build-plugins
just build-plugins --release
just pack-plugins
```

构建把 `linuxinfo.dll`、`liblinuxinfo.so` 或 `liblinuxinfo.dylib` 复制到 crate 目录，并由 `lc-plugin-host --describe` 写出包描述 `plugin.json`（分析器、记录结构与图标都声明在代码中）。桌面安装包和 CLI 包部署 `plugins/linuxinfo/`（`plugin.json`、库与 `locales/`），并把 `lc-plugin-host` 放在主程序旁。`pack-plugins` 另生成本平台可在「设置 → 插件」安装的 `.lcpkg`（`dist-pack/plugins/org.lovelycarve.linuxinfo-<版本>-<平台>.lcpkg`），以本文为说明，带许可文本、来源提交信息和 SHA-256 校验值；GitHub Release 附带每个桌面平台的一份。

发现的插件均视为可信代码，隔离进程不提供操作系统权限沙箱。部署和生命周期见 [插件协议](PLUGIN_PROTOCOL.md)。

## 分析范围

宿主对检材的每个卷识别操作系统，分析器的目标是 `os.linux`：每个识别出的 Linux 系统各运行一次。在目标检材的「任务中心 → 快速分析」中选择系统和「Linux信息」，为该系统建一批任务（每个分析器一个）；命令行用 `analyze run org.lovelycarve.linuxinfo --target <系统 ID>` 运行全部分析器，或 `analyze run org.lovelycarve.linuxinfo/users,logins --target <系统 ID>` 只运行列出的分析器（`analyze ls` 列出检材上的目标与各目标上可运行的分析器）。分析在系统视图上进行：系统卷在根部，`/etc/fstab` 中能对应到检材卷的挂载（如独立的 `/home`、`/boot`、LVM 逻辑卷、Btrfs 子卷）出现在挂载点；Docker 容器作为单独的系统识别。

| 分析器 | 记录类型 | 主要来源 |
| --- | --- | --- |
| `system_info` 系统信息 | `linux.systeminfo` | os-release、发行版标志、hostname、内核版本 |
| `timezone` 时区信息 | `linux.timezone` | timezone / localtime |
| `users` 用户列表 | `linux.user` | passwd、shadow |
| `groups` 用户组 | `linux.group` | group |
| `history` 历史命令 | `linux.shellhistory` | Bash / Zsh 历史 |
| `logins` 登录信息 | `linux.login` | wtmp 的 utmp 记录 |
| `login_failures` 登录失败 | `linux.loginfail` | btmp |
| `boot_times` 开关机时间 | `linux.boot`、`linux.shutdown` | wtmp |
| `network` 网络信息 | `linux.network`、`linux.host` | NetworkManager、OpenWrt UCI、RedHat ifcfg、DHCP 租约、Hosts |
| `usb` USB使用记录 | `linux.usb` | var/log 中的设备相关文本记录 |
| `services` 服务与开机启动项 | `linux.service`、`linux.autostart` | systemd 单元与 target、init.d |
| `software` 软件信息 | `linux.software` | DPKG status、RPM rpmdb.sqlite（经宿主的 `sqlite@1` 服务读取，含 WAL 中的行） |
| `cron` 定时任务 | `linux.cron` | crontab 与用户 cron 文件 |
| `recent` 用户痕迹 | `linux.recent` | GTK XBEL 最近访问 |

每种结果是一种带类型的记录：列的类型、标签与时间线角色在 `records.rs` 中声明，英文标签在 `locales/en.toml`。插件图标与每种记录类型的图标是 `icons/` 下的 SVG，编译进库。结果目录中，用户列表按用户类型、网络信息按来源、软件信息按包管理器、登录信息、登录失败、命令历史、定时任务与应用程序最近访问按用户展开子项。采集到但没有对应列的属性保存在隐藏字段中，记录详情可见。

记录的来源是系统视图中的文件，宿主换算成卷键与卷内路径，可直接定位原文件；utmp 记录另带字节偏移。登录记录按 PID / 终端配对登出；同名服务的不同来源分别保留。GTK 最近访问保留应用、命令、次数与时间；网络租约保留地址、DNS、网关和租期。配置登记、计划时间与实际运行事件分别解释；无时区的日志时间作为本地时间保存，不伪装为 UTC，也不进入全局时间线。

`system_info`、`timezone` 与 `users` 把主机名、时区与用户列表作为画像事实发布（`hostname`、`timezone`、`users`），声明 `requires` 的分析器在同一系统上读取它们。

2.x 版本的单个分析器 `linuxbaseinfo` 发布的结果保留在旧案件中照常读取，不会被新分析器替换；在任务中心删除旧任务即删除它的结果。

## 读取与验证

`evidence.rs` 提供有大小预算的完整文件读取：缺失路径和非文件返回无内容，超限及短读报错。一个分析器失败只使它自己的任务失败，其他分析器照常运行与发布；取消立即停止。宿主与结果受 LPP 上限约束。

```text
just fmt
just clippy-plugins
just test-plugins
just build-plugins
just run-example probe_plugin <镜像路径> org.lovelycarve.linuxinfo '*' <结果.json> [--target <系统 ID>]
just run-example probe_plugin_sources <镜像路径> <结果.json>...
```

`probe_plugin` 在临时案件中为每个分析器走完整的任务流程，打印检材上的目标，输出已发布的记录与每个运行的审计；`'*'` 可换成以逗号分隔的分析器。`probe_plugin_sources` 检查结果中每条来源都能定位到镜像中的文件。

可选真实镜像回归：设置 `LOVELYCARVE_TEST_LINUX_IMAGE` 为本机 Linux 镜像路径并运行 `just build-plugins` 后，执行 `just test linuxinfo_analyzes_every_linux_system_of_a_real_image -- --ignored --nocapture`。私有检材和生成结果不提交仓库。
