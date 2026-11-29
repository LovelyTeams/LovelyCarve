# Windows 注册表配置单元（regf）

主配置单元（文件头 `regf`、文件类型 0，如 SYSTEM、SOFTWARE、SAM、SECURITY、DEFAULT、NTUSER.DAT、UsrClass.dat、Amcache.hve、BCD）
由 vendored notatin 1.0.1（`src-tauri/vendor/notatin`，Apache-2.0）读取，`core::preview::registry` 在其上提供键树、值、已删除单元与搜索。

## 能力

| 项 | 行为 |
| --- | --- |
| 键与值 | 键树按需展开，一个键最多列出 20,000 个子键；值显示名称、Windows 类型名、大小与数据：REG_SZ / REG_EXPAND_SZ / REG_LINK 为文本，REG_MULTI_SZ 逐项列出，REG_DWORD / REG_QWORD 同时给十六进制与十进制，REG_FILETIME 为 UTC 时间，其余类型为十六进制。值详情带完整数据的十六进制（至多 1 MiB，视图显示前 4 KiB） |
| 基本块 | 版本、嵌入的加载路径、最后写入时间、主次序列号与校验和 |
| 事务日志 | 主次序列号不一致（未正常关闭）或校验和不符时，读取同目录的 `<名称>.LOG1` / `<名称>.LOG2` 并回放；回放失败时不带日志打开并给出警告 |
| 已删除的键与值 | 扫描空闲单元恢复。空闲单元不再记录属于哪个键：恢复的键列在「已删除的键」下，按其父键偏移链还原原来的位置；恢复的值列在「已删除的值」下。事务日志中删除的键随原父键列出 |
| 搜索 | 全库搜索键名、值名与值数据（文本、数值的十六进制和十进制、二进制数据的十六进制及其中至少 4 个字符的 UTF-16LE / ASCII 文本），含已删除的项，不区分大小写；最多 1000 个命中，新的搜索打断旧的 |

## 本地补丁

notatin 恢复已删除单元时把文件偏移与 hive bin 总长相比，最后一个 hive bin 从未扫描，只有一个 hive bin 的配置单元什么也恢复不出；
已改为扫描到第一个 hive bin 的偏移加总长。见 `src-tauri/vendor/notatin/LOVELYCARVE.md`。

## 读取上限与限制

- 配置单元与事务日志各自整份读入，上限 512 MiB；读到的字节少于文件长度时报 `corruptData`。
- 事务日志文件本身（文件类型 1、2、6）不作为配置单元打开；旧格式的 `.LOG` 不回放。
- 按父键偏移链还原的位置只说明那些单元曾经的父子关系：父键单元已被重用时，位置可能指向不相关的键；链断开时不显示位置。
- 不显示类名、安全描述符，以及事务日志中键和值的旧版本。

## 桌面与 CLI

原类型视图左侧是键树（根键、按需展开的子键，「已删除的键」和「已删除的值」单列在根旁），右侧是所选键的路径、最后写入时间、值表与值详情；
已删除的项以红字、删除线和「已删除」标签显示，悬停已删除的键显示原位置。顶部搜索框按 Enter 搜索，命中列表代替键树，点击命中打开所在的键并
选中该值。状态栏显示格式版本、已回放的事务日志或「未正常关闭」、校验和不符与解析警告。

CLI `inspect` 按文件头识别（`--as registry`），输出概况与根键；任意键、值与搜索经 `rpc` 读取，`address` 取自上一次结果：

```powershell
lovelycarve-cli -C "<案件目录>" inspect /<别名>/<卷>/Windows/System32/config/SOFTWARE
lovelycarve-cli -C "<案件目录>" rpc fs_registry_key --body '{"imageId":"<检材 ID>","nodeId":"<节点 ID>","parentId":"<目录节点 ID>","address":{"kind":"key","path":"Microsoft\\Windows\\CurrentVersion\\Run"}}'
lovelycarve-cli -C "<案件目录>" rpc fs_registry_search --body '{"imageId":"<检材 ID>","nodeId":"<节点 ID>","parentId":"<目录节点 ID>","query":"powershell"}'
```

`address` 为 `{"kind":"key","path":"<根下路径>"}`、`{"kind":"deleted","parent":"<路径>","offset":<单元偏移>}` 或 `{"kind":"deletedValues"}`；
`fs_registry_value` 另带值在键中的位置 `index`。`parentId` 是配置单元所在目录，缺省时不回放事务日志。

## 验证

- 宿主测试用逐个单元写出的合成配置单元（`core/preview/registry/tests.rs`）：各类型的值、子键列表、已删除的键及其原位置、不属于任何键的
  已删除值、搜索（含二进制数据中的文本）、未正常关闭与校验和不符的基本块、损坏的单元。
- notatin 自带的测试需要其上游 `test_data/`，未随 vendor 目录提供。
