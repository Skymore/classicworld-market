"""Durable scan intent and bounded recovery; no game input in this module."""
import json
import logging
from logging.handlers import RotatingFileHandler
import math
import os
import random
import stat
import threading
import time
import uuid
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from pathlib import Path
from urllib.error import HTTPError, URLError


def atomic_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + '.' + uuid.uuid4().hex + '.tmp')
    try:
        with temporary.open('w', encoding='utf-8') as stream:
            json.dump(value, stream, ensure_ascii=False)
            stream.flush()
            os.fsync(stream.fileno())
        # Windows readers/AV can briefly deny replacement of an open file.
        # Keep the complete old document until replacement succeeds.
        for attempt in range(5):
            try:
                os.replace(temporary, path)
                break
            except PermissionError:
                if attempt == 4:
                    raise
                time.sleep(.02 * (attempt + 1))
    finally:
        temporary.unlink(missing_ok=True)


def read_json(path):
    try:
        value = json.loads(Path(path).read_text(encoding='utf-8'))
        return value if isinstance(value, dict) else {}
    except (OSError, ValueError):
        return {}


def prune_diagnostics(root, budget=256*1024*1024, *, empty_dirs=None):
    """Only our dedicated diagnostic tree; never the upload/capture queue."""
    root = Path(root)
    if root.is_symlink() or getattr(root, 'is_junction', lambda: False)():
        return
    root = root.resolve()
    candidates = []
    # Cache only proven empty directories. Creating a child changes the
    # parent stamp. The caller periodically resets the cache as a fallback.
    prior = empty_dirs or {}
    empty = {}
    folders = [(root, None)]
    size = 0
    # Windows already returns timestamps and sizes with directory entries.
    # Avoid opening and resolving every file in a multi-day scanner history.
    while folders:
        try:
            folder, modified = folders.pop()
            with os.scandir(folder) as entries:
                seen = False
                for entry in entries:
                    seen = True
                    try:
                        if entry.is_symlink():
                            continue
                        info = entry.stat(follow_symlinks=False)
                        if getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                            continue
                        if stat.S_ISDIR(info.st_mode):
                            # On NTFS the parent listing can retain an old
                            # timestamp even after a child is created.
                            if os.name == 'nt':
                                info = os.stat(entry.path, follow_symlinks=False)
                                if info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                                    continue
                            if prior.get(entry.path) == info.st_mtime_ns:
                                empty[entry.path] = info.st_mtime_ns
                            else:
                                folders.append((entry.path, info.st_mtime_ns))
                        elif (stat.S_ISREG(info.st_mode)
                              and entry.name.lower().endswith(('.png', '.jpg', '.jsonl', '.json'))
                              and not entry.name.startswith(('shop_', 'presence_', 'roster_', 'grind_'))):
                            candidates.append((info.st_mtime_ns, info.st_size, entry.path))
                            size += info.st_size
                    except OSError:
                        continue
                if not seen and modified is not None:
                    empty[folder] = modified
        except OSError:
            continue
    if empty_dirs is not None:
        empty_dirs.clear()
        empty_dirs.update(empty)
    if size <= budget:
        return
    for stamp, length, filename in sorted(candidates):
        if size <= budget:
            break
        try:
            path = Path(filename)
            if not path.resolve(strict=True).is_relative_to(root) or path.is_symlink():
                continue
            current = path.stat()
            if current.st_mtime_ns != stamp or current.st_size != length:
                continue
            path.unlink()
            size -= length
        except (OSError, RuntimeError):
            pass  # Recheck a busy or moved file on the next pass.


def retry_after(error, now=None):
    value = (getattr(error, 'headers', None) or {}).get('Retry-After', '')
    try:
        seconds = float(value)
    except (ValueError, TypeError):
        try:
            seconds = parsedate_to_datetime(value).timestamp() - (time.time() if now is None else now)
        except (TypeError, ValueError, OverflowError):
            return 0
    return max(0, seconds) if math.isfinite(seconds) else 0


def retry_delay(attempt, error=None):
    # A server embargo is a lower bound, including HTTP-date Retry-After.
    delay = min(30, 2 ** min(max(0, attempt - 1), 5)) * random.uniform(.8, 1)
    if isinstance(error, HTTPError) and error.code == 409 and getattr(error, 'scanner_action', None) in ('claim', 'heartbeat', 'complete'):
        # The service is reachable. Recheck ownership promptly after expiry;
        # network outages still use exponential backoff.
        delay = min(delay, 2)
    return max(delay, retry_after(error))


def system_memory_status():
    """Windows available commit, not just physical RAM or process working set."""
    if os.name != 'nt':
        return {}
    import ctypes
    class MemoryStatus(ctypes.Structure):
        _fields_ = [('length', ctypes.c_uint32), ('load', ctypes.c_uint32)] + [
            (name, ctypes.c_uint64) for name in (
                'total_physical', 'available_physical', 'commit_limit', 'available_commit',
                'total_virtual', 'available_virtual', 'extended_virtual')]
    status = MemoryStatus()
    status.length = ctypes.sizeof(status)
    if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
        return {}
    return dict(system_physical_available_bytes=status.available_physical,
                system_commit_limit_bytes=status.commit_limit,
                system_commit_available_bytes=status.available_commit)


def memory_exhausted(error):
    """Identify allocation failures without importing OpenCV during low memory."""
    if isinstance(error, MemoryError):
        return True
    if isinstance(error, OSError) and (getattr(error, 'winerror', None) in (8, 14, 1455)
                                      or getattr(error, 'errno', None) == 12):
        return True
    return (type(error).__module__.split('.')[0] == 'cv2'
            and getattr(error, 'code', None) == -4)


def recovery_error(error):
    """Unwrap explicit generic route wrappers, preserving typed stop decisions."""
    from free_market_route import RouteError
    seen=set()
    while type(error) in (RuntimeError, RouteError) and error.__cause__ is not None:
        if id(error) in seen:break
        seen.add(id(error));error=error.__cause__
    return error


def bounded_recovery_failure(error):
    from free_market_route import PositionSyncError
    from packet_keybindings import PacketKeyBindingError
    from vmware_keyboard_bridge import transport_failure
    error=recovery_error(error)
    return (isinstance(error,PositionSyncError)
            or isinstance(error,PacketKeyBindingError) and error.recoverable
            or transport_failure(error) is not None)


CHANNEL_STALL_COOLDOWN = 300


def recovery_cooldown(error, position_failures=0):
    """Seconds to wait before the next attempt when retrying sooner would only repeat a stall."""
    from channel_packet_state import PacketChannelConfirmationError
    error=recovery_error(error)
    if (isinstance(error,PacketChannelConfirmationError)
            and error.reason=='channel_change_not_started' and position_failures>=3):
        return CHANNEL_STALL_COOLDOWN
    return 0


def failure_state(error, position_failures=0):
    error=recovery_error(error)
    from vmware_keyboard_bridge import transport_failure
    if transport_failure(error):
        if position_failures < 3:
            return 'rebuilding','虚拟键盘连接中断，正在重新同步。'
        return 'needs_attention','虚拟键盘连接连续失败，扫描已暂停。请检查虚拟机共享目录和键盘中继。'
    if memory_exhausted(error):
        return 'needs_attention', '系统内存不足，扫描已暂停。请关闭占用内存的程序或重启游戏后重新开始。'
    from keyboard_bindings import KeyBindingError, KeyBindingMenuError
    from packet_keybindings import PacketKeyBindingError
    if isinstance(error,PacketKeyBindingError):
        if error.recoverable and position_failures < 3:
            return 'rebuilding','键位收包已变化，正在重新连接并同步。'
        detail={
            'connection_unavailable':'收包连接不可用',
            'waiting_for_keymap':'尚未收到完整键表',
            'waiting_for_active_preset':'尚未收到当前预设',
            'unsupported_preset_record':'当前预设格式未支持',
            'unsupported_keymap_layout':'键表格式未支持',
            'keymap_edited_waiting_for_snapshot':'改键后尚未收到新键表',
            'movement_keys_incomplete':'跳跃或方向键数据不完整',
        }.get(error.reason,'键位数据未就绪')
        return 'needs_attention','键位同步失败：'+detail+'。请重新登录游戏后再开始扫描。'
    if isinstance(error,KeyBindingMenuError):
        return 'needs_attention','键盘设置界面未能正常打开或关闭，请关闭遮挡窗口后停止并重新开始扫描。'
    if isinstance(error,KeyBindingError):
        return 'needs_attention','未能确认移动和跳跃键，请关闭遮挡窗口后停止并重新开始扫描。'
    from free_market_route import MapResourceError, PositionSyncError
    from channel_packet_state import PacketChannelConfirmationError
    if isinstance(error,PacketChannelConfirmationError):
        if error.reason=='channel_change_not_started':
            if position_failures>=3:
                return 'waiting_game','游戏连续没有切换频道，5 分钟后自动重试。'
            return 'rebuilding','游戏没有切换频道，正在重试。'
        if position_failures>=3:
            return 'needs_attention','频道收包连续失败，已停止重复切频道。请报 Bug 或开启远程调试。'
        return 'rebuilding','未收到目标频道确认，正在重建收包。'
    if isinstance(error, PositionSyncError):
        if position_failures >= 3:
            return "needs_attention", "位置同步连续失败，已停止重复切频道。请报 Bug 或开启远程调试；处理后点击停止再开始。"
        return "rebuilding", "游戏已连接，但位置同步未恢复，正在重建收包。"
    if getattr(error, 'shop_window_unconfirmed', False):
        return 'needs_attention', '离店状态未能确认，扫描已暂停。请报 Bug 或开启远程调试。'
    if isinstance(error, MapResourceError):
        return 'needs_attention', '地图导航数据读取失败，请检查地图路径配置或更新扫描器，修复后停止并重新开始。'
    if isinstance(error, HTTPError):
        if error.code in (408, 429) or error.code >= 500:
            return 'recovering_network', f'任务服务暂时不可用（HTTP {error.code}），正在重试。'
        if error.code == 409:
            if getattr(error, 'scanner_action', None) == 'claim':
                return 'rebuilding', '已有扫描占用任务，正在等待释放。'
            if getattr(error, 'scanner_action', None) in ('heartbeat', 'complete'):
                return 'rebuilding', '任务已过期，正在重新领取。'
            return 'rebuilding', '任务状态已变化，正在重新确认。'
        return 'needs_attention', f'任务请求被拒绝（HTTP {error.code}），请检查登录及权限。'
    if isinstance(error, (TimeoutError, ConnectionError, URLError)):
        return 'recovering_network', '任务连接中断，正在等待网络恢复。'
    if isinstance(error, OSError):
        return 'needs_attention', '本地读写失败，请检查磁盘空间和文件权限。'
    return 'waiting_game', '游戏尚未就绪，正在恢复前台；登录连接后自动继续。'


class ScanIntent:
    """A stop tombstone wins even if writing the intent file is interrupted."""
    def __init__(self, home):
        self.home = Path(home)
        self.path = self.home / 'scan-intent.json'
        self.tombstone = self.home / 'scan-stopped'
        self.permit = self.home / 'scan-running'
        self.lock = threading.RLock()

    def load(self):
        value = read_json(self.path)
        if self.tombstone.exists() or not self.permit.exists():
            value['enabled'] = False
        return value

    def start(self, hwnd, session=None):
        with self.lock:
            value = dict(enabled=True, window=hwnd, session=session or uuid.uuid4().hex,
                         updated_at=time.time())
            atomic_json(self.path, value)
            with self.permit.open('wb') as stream:
                stream.write(b'1')
                stream.flush()
                os.fsync(stream.fileno())
            self.tombstone.unlink(missing_ok=True)
            return value

    def stop(self):
        with self.lock:
            # Removing an existing permit needs no allocation, even when the
            # volume cannot create a new tombstone or replace a JSON document.
            self.permit.unlink(missing_ok=True)
            self.home.mkdir(parents=True, exist_ok=True)
            with self.tombstone.open('w', encoding='utf-8') as stream:
                stream.write('user stopped\n')
                stream.flush()
                os.fsync(stream.fileno())
            atomic_json(self.path, dict(enabled=False, updated_at=time.time()))


class RecoveryLog:
    def __init__(self, home, name='scan-recovery'):
        home = Path(home)
        home.mkdir(parents=True, exist_ok=True)
        self.logger = logging.Logger('scanner-recovery')
        handler = RotatingFileHandler(home / (name + '.jsonl'), maxBytes=2*1024*1024,
                                      backupCount=4, encoding='utf-8', delay=True)
        handler.setFormatter(logging.Formatter('%(message)s'))
        self.logger.addHandler(handler)

    def event(self, event, **fields):
        handler = self.logger.handlers[0]
        with handler.lock:
            self.logger.info(json.dumps(dict(time=datetime.now(timezone.utc).isoformat(),
                                            component='scanner', event=event, **fields), ensure_ascii=False))
            handler.close()

    def close(self):
        for handler in self.logger.handlers:
            handler.close()


class RotatingOutput:
    """Bound the existing print/traceback log without changing diagnostic pipes."""
    def __init__(self, path):
        self.handler = RotatingFileHandler(path, maxBytes=4*1024*1024, backupCount=3, encoding='utf-8')
        self.handler.setFormatter(logging.Formatter('%(message)s'))

    def write(self, value):
        if value.strip():
            self.handler.handle(logging.LogRecord('collector', logging.INFO, '', 0, value.rstrip(), (), None))
        return len(value)

    def flush(self):
        self.handler.flush()

    def close(self):
        self.handler.close()

    def isatty(self):
        return False
