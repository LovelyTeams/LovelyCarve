# 属性列表（plist）

二进制（`bplist00`）、XML 与 OpenStep 文本格式的属性列表由 `plist` crate 1.10 读取，`core::preview::plist_preview` 转为带类型的树。

| 项 | 行为 |
| --- | --- |
| 识别 | 文件头 `bplist00`；前 1 KiB 的 UTF-8 文本以 `<plist` 元素开始（可带 XML 声明与 DOCTYPE）；或 `.plist` 扩展名 |
| 类型 | 字典（保持键的顺序）、数组、字符串、整数、实数、布尔值、日期（UTC）、数据（前 64 字节的十六进制与总长度）与 UID |
| 嵌套 | 数据本身是二进制 plist 时一并展开，至多 4 层 |
| NSKeyedArchiver | `$archiver` 为 NSKeyedArchiver 时另有「解档」视图：从 `$top` 按 UID 解析 `$objects`，NSDictionary、NSArray、NSSet、NSOrderedSet、NSString、NSData、NSDate 与 NSUUID 还原为对应类型，其余对象显示类名及其字段；`$null` 为空，循环引用显示为 UID |
| 上限 | 整份读入至多 64 MiB；树至多 200,000 个节点、128 层，超出时截断并在状态栏标出 |

## 桌面与 CLI

原类型视图是键 / 类型 / 值树：容器显示项数，数据显示开头的十六进制与字节数。筛选框只留匹配的节点及其上级；「全部展开」「全部折叠」；
归档文件可在「原始」与「解档」之间切换。文本与十六进制视图仍显示原始字节。

CLI `inspect` 按 `bplist00` 文件头或 `.plist` 扩展名识别（`--as plist`），输出与原类型视图相同的树（JSON），`encoding` 为 `binary`、`xml` 或 `ascii`（OpenStep）。

## 限制与验证

- 内容识别只看 UTF-8 的 XML；UTF-16 编码的 XML plist 靠 `.plist` 扩展名或 `--as plist` 打开。不写入。
- 宿主测试覆盖 XML 的类型与键顺序、OpenStep 文本、NSKeyedArchiver 解档、数据中嵌套的二进制 plist 与损坏文件；前端测试覆盖内容识别与树的筛选。
