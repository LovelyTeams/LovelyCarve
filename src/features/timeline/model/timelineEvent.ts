import { sourceText, type Translator } from '../../../i18n/translate';
import type { TimelineRow } from '../../../lib/ipc/timeline';
import { dataTypeLabel } from './timelineView';

/** Events plugins wrote. Their flag is the role of a time, their source the plugin. */
export const PLUGIN_EVENT = 2;

/** What the time of a plugin record means, by the role its schema gives the field. A role no
 *  plugin of ours uses shows as it is. */
export function roleLabel(role: string, tr: Translator = sourceText): string {
  switch (role) {
    case 'accessed': case 'opened': case 'recent_access': case 'viewed': return tr('访问');
    case 'added': return tr('添加');
    case 'alarm': return tr('响铃');
    case 'app': return tr('应用使用');
    case 'boot': return tr('开机');
    case 'call': return tr('通话');
    case 'closed': case 'completed': case 'dismissed': return tr('结束');
    case 'command': return tr('执行命令');
    case 'connected': case 'usb': return tr('连接');
    case 'crash': return tr('崩溃');
    case 'created': return tr('创建');
    case 'deleted': return tr('删除');
    case 'download': case 'downloaded': return tr('下载');
    case 'due': return tr('到期');
    case 'event': return tr('日程');
    case 'install': case 'installed': return tr('安装');
    case 'interaction': return tr('往来');
    case 'lease_observed': return tr('获得地址');
    case 'located': case 'location': case 'parked': return tr('位置');
    case 'login': return tr('登录');
    case 'login_failed': return tr('登录失败');
    case 'logout': return tr('注销');
    case 'message': return tr('消息');
    case 'modified': return tr('修改');
    case 'notified': return tr('通知');
    case 'password_changed': return tr('修改密码');
    case 'payment': case 'purchase': return tr('付款');
    case 'played': case 'playback': return tr('播放');
    case 'received': return tr('收到');
    case 'requested': return tr('请求');
    case 'run': return tr('运行');
    case 'searched': return tr('搜索');
    case 'seen': return tr('出现');
    case 'shared': return tr('共享');
    case 'shutdown': return tr('关机');
    case 'sleep': return tr('睡眠');
    case 'state': return tr('状态变化');
    case 'used': return tr('使用');
    case 'visited': return tr('到访');
    case 'workout': return tr('运动');
    default: return role;
  }
}

/** What happened, in a word. */
export function eventLabel(row: Pick<TimelineRow, 'data_type' | 'tl_flag'>, tr: Translator = sourceText): string {
  if (!row.tl_flag) return dataTypeLabel(row.data_type, tr);
  return row.data_type === PLUGIN_EVENT ? roleLabel(row.tl_flag, tr) : row.tl_flag;
}

/** Where the event is from: the plugin's name, or the volume. */
export function sourceLabel(
  row: Pick<TimelineRow, 'data_type' | 'from_app'>,
  pluginName: (id: string) => string,
  tr: Translator = sourceText,
): string {
  if (row.data_type === PLUGIN_EVENT) return pluginName(row.from_app);
  return row.from_app || tr('文件系统');
}
