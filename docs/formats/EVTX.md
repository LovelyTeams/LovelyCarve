# Windows 事件日志（EVTX）

Windows Vista 及以后的事件日志（`.evtx`，文件头 `ElfFile\0`）由 vendored `evtx` 0.15.1（`src-tauri/vendor/evtx`，MIT OR Apache-2.0）
读取块与记录，并把每条记录的 BinXML 渲染为 XML。`core::preview::evtx` 在此之上为每条记录建立 System 字段索引，在后端筛选、排序和分页，
单条事件按需渲染。

## 能力

| 项 | 行为 |
| --- | --- |
| 文件与块 | 按文件头之后的 64 KiB 块逐个读取，不依赖文件头记录的块数，未正常关闭和循环覆盖后的日志照常读取；全零块跳过。文件头、块头与记录区的 CRC32 不符只作警告 |
| 记录 | 活动记录，以及 evtx 从块的未分配空间（清空的块、最后一条记录之后的空隙）雕刻出的旧记录，后者标为「已恢复」 |
| 索引字段 | Provider（`Name`，缺省时 `EventSourceName`）、EventID、Level、Keywords、TimeCreated 与 EventRecordID。导出的日志会为记录头重新编号，记录号取 XML 中的 EventRecordID，与事件查看器一致 |
| 时间 | TimeCreated 的 UTC 时间，100 ns 精度；没有时用记录头的写入时间 |
| 级别 | 按事件查看器归类：0 与 4 为信息；关键字含审核成功（`0x0020000000000000`）或审核失败（`0x0010000000000000`）位时归为审核成功 / 失败；5 以上的自定义级别归为其他 |
| 筛选 | 级别（可多选）；事件 ID，写法与事件查看器相同（`4624, 4688-4690, -4634`，前缀 `-` 排除）；来源（不区分大小写的全名）；关键字（属性值与元素文本，不含元素名、属性名和 `Data/@Name` 字段名，不区分大小写）。按 TimeCreated 新旧排序，同一时间按记录号 |
| 详情 | 事件数据（EventData 按 `Name` 列出，没有名称的为 `Data[n]`；UserData 去掉包装元素后按路径列出）、全部 System 字段、记录所在块与文件偏移，以及缩进的 XML。转发事件自带的 `RenderingInfo/Message` 一并显示 |

## 读取上限与完整性

- 日志整份读入，上限 512 MiB，超出时报 `resourceLimit`；读到的字节少于文件长度时报 `corruptData`，不建立部分索引。
- 文件在最后一块中被截断时，截断点之前的记录照常读取，跨过截断点的记录标为无法解析，不按补零后的内容渲染。
- 记录读不出或渲染失败时计入「无法解析」，原因列入警告（列出前 200 条，其余只计数）。
- 不读取消息表：事件的描述文字需要提供程序的消息 DLL 或日志归档的 `LocaleMetaData\*.MTA`，原类型视图只显示事件数据；转发事件自带的
  `RenderingInfo` 除外。
- 不读取 Windows XP / 2003 的 `.evt` 格式。

## 桌面与 CLI

原类型视图顶部是筛选条：关键字、事件 ID、来源和各级别的计数开关，有条件时显示「重置筛选」。下方是事件表（时间、级别、事件 ID、来源与
事件数据摘要），点击时间列头切换新旧顺序，滚动时分页读取；选中一行在下方（面板较宽时在右侧）显示「字段」与「XML」。状态栏显示格式版本、
未正常关闭、校验和不符、已恢复与无法解析的记录数和警告，以及符合条件的事件数。

CLI `inspect` 按文件头或 `.evtx` 扩展名识别（`--as evtx`），输出日志概况；记录与单条事件经 `rpc` 读取：

```powershell
lovelycarve-cli -C "<案件目录>" inspect /<别名>/<卷>/Windows/System32/winevt/Logs/Security.evtx
lovelycarve-cli -C "<案件目录>" rpc fs_evtx_records --body '{"imageId":"<检材 ID>","nodeId":"<节点 ID>","query":{"eventIds":"4624,4625","levels":["auditFailure"]},"offset":0,"limit":100}'
lovelycarve-cli -C "<案件目录>" rpc fs_evtx_event --body '{"imageId":"<检材 ID>","nodeId":"<节点 ID>","index":0}'
```

`query` 的字段为 `levels`（`critical`、`error`、`warning`、`information`、`verbose`、`auditSuccess`、`auditFailure`、`other`）、`eventIds`、
`provider`、`text` 与 `order`（`newest` / `oldest`）；`index` 取自记录行。事件 ID 写法无效时错误码为 `invalidInput`。

## 本地改动

vendored evtx 只改了清单：去掉 serde_json 的 `preserve_order`（Cargo 的特性合并会让宿主所有 JSON 对象改按插入顺序，改变 CLI 输出）
与 log 的静态级别，并去掉 `evtx_dump` 等程序及其依赖。见 `src-tauri/vendor/evtx/LOVELYCARVE.md`。

## 验证

- `src-tauri/test_data/evtx/`：evtx 项目 CI 生成的两份导出日志（137 与 4 个事件），附 Windows 为每个事件报告的 System 字段（来源、许可证与
  SHA-256 见该目录 README）；宿主测试逐条核对索引，并覆盖筛选、排序、分页、详情，以及块头损坏、文件截断与记录字节损坏。
- `EVTX_ORACLE_DIR`：放入 `<名称>.evtx` 和 `Get-WinEvent -Path <名称>.evtx -Oldest | ForEach-Object { $_.ToXml() }` 写出的 `<名称>.xml`，
  `just test index_matches_windows_on_external_logs` 逐条比较 EventRecordID、EventID、Level、Provider 与 Keywords。
- vendored 库自带的单元测试需要上游仓库的样本，方法见 `src-tauri/vendor/evtx/LOVELYCARVE.md`。
