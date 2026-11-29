"""Grind tracker in the collector window: live state, settings, history,
background calibration and the always-on-top overlay.

The capture process owns the tracker and writes captures/grind_state.json;
this process only reads it, edits captures/grind/settings.json, and learns
captures/grind/protocol.json from the recorded frames.
"""
import contextlib
import ctypes
import os
import json
import sqlite3
import threading
import time
import uuid
from pathlib import Path

from grind_tracker import DEFAULTS, NESTED, exclusion_ids, load_settings, write_json

CALIBRATE_EVERY = 300
CALIBRATE_BYTES = 96 * 1024 * 1024
OVERLAY_SIZES = dict(slim=(296, 230), compact=(730, 185), standard=(330, 640), detailed=(360, 785), rail=(140, 550), big=(290, 380))
GWL_EXSTYLE = -20
WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE = 0x80000, 0x80, 0x40000, 0x8000000
WS_EX_TRANSPARENT = 0x20
SW_HIDE, SW_SHOWNOACTIVATE = 0, 4
OVERLAY_SCALE = (0.6, 2.0)
WDA_NONE, WDA_EXCLUDEFROMCAPTURE = 0, 0x11
WM_HOTKEY, WM_APP = 0x0312, 0x8000
MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, MOD_NOREPEAT = 1, 2, 4, 8, 0x4000
HOTKEY_ACTIONS = ('overlay', 'pause', 'end')


def parse_hotkey(text):
    """(modifiers, virtual key) of "Ctrl+Alt+O"; None for empty or unsupported."""
    if not isinstance(text, str) or not text.strip():
        return None
    mods, key = 0, None
    for part in [x.strip().lower() for x in text.split('+') if x.strip()]:
        if part in ('ctrl', 'control'):
            mods |= MOD_CONTROL
        elif part == 'alt':
            mods |= MOD_ALT
        elif part == 'shift':
            mods |= MOD_SHIFT
        elif part == 'win':
            mods |= MOD_WIN
        elif len(part) == 1 and (part.isalpha() or part.isdigit()):
            key = ord(part.upper())
        elif part.startswith('f') and part[1:].isdigit() and 1 <= int(part[1:]) <= 12:
            key = 0x70 + int(part[1:]) - 1
        else:
            return None
    # A bare letter would fire while typing in the game.
    if key is None or (mods == 0 and key < 0x70):
        return None
    return mods, key


class Hotkeys:
    """System-wide hotkeys (RegisterHotKey) on their own message thread."""
    def __init__(self, service):
        self.service = service
        self.thread_id = None
        self.errors = {}
        self.thread = threading.Thread(target=self.loop, daemon=True, name='grind-hotkeys')

    def start(self):
        self.thread.start()

    def reload(self):
        if self.thread_id:
            ctypes.windll.user32.PostThreadMessageW(self.thread_id, WM_APP, 0, 0)

    def stop(self):
        if self.thread_id:
            ctypes.windll.user32.PostThreadMessageW(self.thread_id, 0x0012, 0, 0)  # WM_QUIT

    def register(self, user):
        for number in range(1, len(HOTKEY_ACTIONS) + 1):
            user.UnregisterHotKey(None, number)
        self.errors = {}
        keys = self.service.settings().get('hotkeys') or {}
        for number, action in enumerate(HOTKEY_ACTIONS, 1):
            combo = keys.get(action)
            parsed = parse_hotkey(combo)
            if combo and parsed is None:
                self.errors[action] = 'invalid'
            elif parsed and not user.RegisterHotKey(None, number, parsed[0] | MOD_NOREPEAT, parsed[1]):
                self.errors[action] = 'taken'

    def loop(self):
        from ctypes import wintypes
        user = ctypes.windll.user32
        self.thread_id = ctypes.windll.kernel32.GetCurrentThreadId()
        message = wintypes.MSG()
        user.PeekMessageW(ctypes.byref(message), None, 0, 0, 0)  # create the queue
        self.register(user)
        while user.GetMessageW(ctypes.byref(message), None, 0, 0) > 0:
            if message.message == WM_APP:
                self.register(user)
            elif message.message == WM_HOTKEY and 1 <= message.wParam <= len(HOTKEY_ACTIONS):
                try:
                    self.service.hotkey(HOTKEY_ACTIONS[message.wParam - 1])
                except Exception as error:
                    print(f'Grind hotkey failed ({type(error).__name__}).', flush=True)
        for number in range(1, len(HOTKEY_ACTIONS) + 1):
            user.UnregisterHotKey(None, number)


class GrindService:
    def __init__(self, folder, assets=None):
        self.updater = None   # (status() -> dict, update() -> None) from the collector window
        self.folder = Path(folder)
        self.data = self.folder / 'grind'
        self.assets = assets
        self.overlay = None
        self.overlay_hwnd = None
        self.move_timer = None
        self.fit_height = None
        self.stop = threading.Event()
        self.calibrating = False
        self.last_calibration = None
        self.lock = threading.Lock()
        self.hotkeys = None
        self.mouse = None   # grind_overlay_mouse.OverlayMouse: the overlay's clicks and drags
        self.rebuild = None  # grind_rebuild process, while a parser fix is being rebuilt
        from grind_sync import RunSync
        self.sync = RunSync(self.folder)
        from grind_settings_sync import SettingsSync
        self.shared = SettingsSync(self)   # the account's settings, shared with the site

    # ----- data for the pages -------------------------------------------
    def settings(self):
        return load_settings(self.data / 'settings.json')

    def save_settings(self, changes, share=True):
        """`share`: also send the shared choices to the account (False while taking its own)."""
        if not isinstance(changes, dict):
            raise ValueError('invalid_request')
        from grind_settings_sync import flat
        with self.lock:
            current = self.settings()
            before = flat(current)
            for key, value in changes.items():
                if key in NESTED and isinstance(value, dict):
                    current[key].update({k: v for k, v in value.items() if k in DEFAULTS[key]})
                elif key in ('exclude_loot', 'exclude_used'):
                    current[key] = exclusion_ids(value)   # 物品排除: item IDs only, never trusted as sent
                elif key in DEFAULTS and key not in NESTED:
                    current[key] = value
            if not write_json(self.data / 'settings.json', current):
                raise ValueError('unavailable')
        self.apply_overlay(current)
        if 'hotkeys' in changes and self.hotkeys:
            self.hotkeys.reload()
        if share and flat(current) != before:   # not for the overlay's position and the like
            self.shared.changed_here()
        return current

    def command(self, action):
        """Pause / resume / end for the capture process (grind_tracker.Tracker.command)."""
        if action not in ('pause', 'resume', 'toggle', 'end'):
            raise ValueError('invalid_request')
        if not write_json(self.data / 'command.json', dict(id=uuid.uuid4().hex, action=action, at=time.time())):
            raise ValueError('unavailable')
        return True

    def hotkey(self, action):
        if action == 'overlay':
            settings = self.settings()
            self.save_settings(dict(overlay=dict(enabled=not settings['overlay']['enabled'])))
        elif action == 'pause':
            self.command('toggle')
        elif action == 'end':
            self.command('end')

    def update_status(self):
        """{state, version} of a client update the overlay can offer, or None."""
        if not self.updater:
            return None
        try:
            status = self.updater[0]()
        except Exception:
            return None
        return dict(state='requested' if status.get('update_requested') else status.get('updates'),
                    version=status.get('update_version'))

    def request_update(self):
        if not self.updater or (self.update_status() or {}).get('state') != 'ready_to_update':
            raise ValueError('unavailable')
        self.updater[1]()
        return True

    def language(self):
        """The collector window's language choice, so the overlay matches it."""
        try:
            prefs = json.loads((self.folder.parent / 'desktop-settings.json').read_text(encoding='utf-8'))
            return prefs.get('language') if prefs.get('language') in ('zh', 'en', 'ko') else 'system'
        except (OSError, ValueError, AttributeError):
            return 'system'

    def overlay_size(self, overlay):
        width, height = OVERLAY_SIZES.get(overlay['layout'], OVERLAY_SIZES['standard'])
        fields = overlay.get('fields') or []
        if 'dps' in fields:
            if overlay['layout'] == 'compact':
                width += 110
            else:
                height += 30
        if 'party' in fields:
            height += 270 if overlay['layout'] == 'rail' else 230
        scale = min(OVERLAY_SCALE[1], max(OVERLAY_SCALE[0], float(overlay['scale'] or 1)))
        # Once the page has reported its card's height the window takes exactly that.
        return int(width * scale), self.fit_height or int(height * scale)

    def live(self):
        try:
            state = json.loads((self.folder / 'grind_state.json').read_text(encoding='utf-8'))
        except (OSError, ValueError):
            return None
        state['stale'] = not 0 <= time.time() - state.get('alive_at', 0) <= 15
        return state

    def history(self, limit=100):
        path = self.data / 'history.sqlite'
        if not path.exists():
            return []
        try:
            with contextlib.closing(sqlite3.connect(path)) as db:
                rows = db.execute('SELECT summary FROM runs ORDER BY started_at DESC LIMIT ?', (limit,)).fetchall()
        except sqlite3.Error:
            return []
        out = []
        from grind_pricing import Prices
        prices = Prices(self.data / 'prices.json')
        for (raw,) in rows:
            try:
                run = json.loads(raw)
            except ValueError:
                continue
            run.pop('recent', None)
            name = (prices.map(run.get('map_id')) or {}).get('name')
            if name:
                run['map_name'] = name
            for segment in run.get('segments', []):
                name = (prices.map(segment.get('map_id')) or {}).get('name')
                if name:
                    segment['map_name'] = name
            out.append(run)
        return out

    def calibration(self):
        try:
            return json.loads((self.data / 'calibration.json').read_text(encoding='utf-8'))
        except (OSError, ValueError):
            return None

    def run(self, name, value=None):
        if name == 'state':
            return dict(live=self.live(), settings=self.settings(),
                        calibrating=self.calibrating, calibration=self.calibration(),
                        hotkey_errors=dict(self.hotkeys.errors) if self.hotkeys else {})
        if name == 'command':
            return self.command(value)
        if name == 'history':
            shares = self.sync.shares()
            return [dict(run, share_url=shares.get(run.get('id'))) for run in self.history()]
        if name == 'run':
            shares = self.sync.shares()
            run = next((r for r in self.history(500) if r.get('id') == value), None)
            return dict(run, share_url=shares.get(value)) if run else None
        if name == 'share':
            if not isinstance(value, dict) or not isinstance(value.get('id'), str):
                raise ValueError('invalid_request')
            return self.sync.share(value['id'], value.get('show_name', True), value.get('show_profit', True))
        if name == 'open_share':
            # Only this site's share pages (/g/<code>), in the default browser.
            import re
            import webbrowser
            from grind_sync import ALLOWED
            if not isinstance(value, str) or not re.fullmatch(r'[A-Za-z0-9_-]{4,32}', value):
                raise ValueError('invalid_request')
            webbrowser.open(f'{ALLOWED[0]}/g/{value}')
            return True
        if name == 'compare':
            if not isinstance(value, str):
                raise ValueError('invalid_request')
            return self.sync.compare(value)
        if name == 'settings':
            return self.save_settings(value)
        if name == 'calibrate':
            threading.Thread(target=self.calibrate_once, args=(True,), daemon=True).start()
            return True
        raise ValueError('invalid_request')

    # ----- background calibration ---------------------------------------
    def start(self):
        threading.Thread(target=self.calibrate_loop, daemon=True, name='grind-calibrate').start()
        threading.Thread(target=self.sync.loop, args=(self.stop,), daemon=True, name='grind-sync').start()
        self.shared.start(self.stop)
        # Recordings go to the site too (internal testing: always, no option): a parser
        # fix can then be checked against everyone's sessions.
        from grind_frames import upload_loop
        threading.Thread(target=upload_loop, args=(self.data / 'frames', self.sync.config, self.stop),
                         daemon=True, name='grind-frame-upload').start()
        if not self.settings()['record_frames']:
            self.save_settings(dict(record_frames=True))   # the option was removed: always record
        # Rebuild after a parser fix in its own low-priority process (grind_rebuild): as a
        # thread here it starved capture and the window (2026-11-17).
        try:
            from grind_rebuild import start as start_rebuild
            self.rebuild = start_rebuild(self.folder)
        except Exception as error:
            print(f'Grind rebuild unavailable ({type(error).__name__}).', flush=True)
        self.apply_overlay(self.settings())
        self.hotkeys = Hotkeys(self)
        self.hotkeys.start()
        if os.name == 'nt':
            from grind_overlay_mouse import OverlayMouse
            self.mouse = OverlayMouse(self)
            self.mouse.start()

    def calibrate_loop(self):
        while not self.stop.wait(30):
            if self.last_calibration and time.time() - self.last_calibration < CALIBRATE_EVERY:
                continue
            self.calibrate_once()

    def calibrate_once(self, force=False):
        from grind_calibrate import calibrate, complete, summary
        from grind_frames import frame_files, read_frames
        from grind_protocol import load_profile, save_profile
        if self.calibrating:
            return
        current = load_profile(self.data / 'protocol.json')
        if complete(current) and not force:
            return
        files = sorted(frame_files(self.data / 'frames'), key=lambda p: p.stat().st_mtime, reverse=True)
        chosen, total = [], 0
        for path in files:
            size = path.stat().st_size
            if chosen and total + size > CALIBRATE_BYTES:
                break
            chosen.append(path)
            total += size
        if not chosen:
            return
        self.calibrating = True
        try:
            learned = calibrate(read_frames(sorted(chosen)))
            merged = merge_profiles(current, learned)
            save_profile(self.data / 'protocol.json', merged)
            write_json(self.data / 'calibration.json', dict(at=time.time(), files=len(chosen), bytes=total,
                       summary=[dict(label=a, state=b) for a, b in summary(merged)], evidence=learned.get('evidence')))
        finally:
            self.calibrating = False
            self.last_calibration = time.time()

    # ----- overlay -------------------------------------------------------
    def apply_overlay(self, settings):
        overlay = settings['overlay']
        want = settings['enabled'] and overlay['enabled'] and not self.stop.is_set()
        try:
            import webview
        except ImportError:
            return
        if want and self.overlay is None and self.assets is not None:
            width, height = self.overlay_size(overlay)
            self.overlay_shape = (width, height)
            x, y = overlay['x'], overlay['y']
            if x is None or y is None:
                screen = webview.screens[0] if webview.screens else None
                x = (screen.width - width - 24) if screen else 40
                y = 96
            self.overlay = webview.create_window('枫叶市集 · 刷图 · mxd.ruit.me', self.assets, js_api=OverlayAPI(self),
                width=width, height=height, x=x, y=y, resizable=False, frameless=True, easy_drag=False,   # grind_overlay_mouse moves it
                on_top=True, focus=False, transparent=True, shadow=False, background_color='#000000')
            self.overlay.events.shown += lambda: self.style_overlay(settings)
            self.overlay.events.moved += lambda *_: self.overlay_moved()
        elif not want and self.overlay is not None:
            window, self.overlay, self.overlay_hwnd = self.overlay, None, None
            try:
                window.destroy()
            except Exception:
                pass
        elif self.overlay is not None:
            shape = self.overlay_size(overlay)
            if shape != getattr(self, 'overlay_shape', None):
                self.overlay_shape = shape
                try:
                    self.overlay.resize(*shape)
                except Exception:
                    pass
            self.style_overlay(settings)

    def style_overlay(self, settings):
        """No focus; no taskbar button unless streaming; optionally hidden from captures."""
        if self.overlay is None:
            return
        try:
            handle = self.overlay.native.Handle
            hwnd = int(handle.ToInt64()) if hasattr(handle, 'ToInt64') else int(handle)
        except Exception:
            return
        self.overlay_hwnd = hwnd
        user = ctypes.windll.user32
        user.GetWindowLongPtrW.restype = ctypes.c_ssize_t
        user.SetWindowLongPtrW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_ssize_t]
        before = user.GetWindowLongPtrW(ctypes.c_void_p(hwnd), GWL_EXSTYLE)
        stream = bool(settings['overlay'].get('stream'))
        styles = overlay_styles(before, stream, bool(settings['overlay'].get('mouse_through')))
        if styles != before:
            # The taskbar only drops the button when the style changes while the window is hidden.
            user.ShowWindow(ctypes.c_void_p(hwnd), SW_HIDE)
            user.SetWindowLongPtrW(ctypes.c_void_p(hwnd), GWL_EXSTYLE, styles)
            user.ShowWindow(ctypes.c_void_p(hwnd), SW_SHOWNOACTIVATE)
        affinity = WDA_EXCLUDEFROMCAPTURE if settings['overlay']['hide_in_capture'] and not stream else WDA_NONE
        user.SetWindowDisplayAffinity(ctypes.c_void_p(hwnd), affinity)

    def overlay_moved(self):
        """The overlay is dragged directly; remember where it was left."""
        if self.move_timer:
            self.move_timer.cancel()
        self.move_timer = threading.Timer(0.6, self.save_overlay_position)
        self.move_timer.daemon = True
        self.move_timer.start()

    def save_overlay_position(self):
        window = self.overlay
        if window is None:
            return
        try:
            x, y = int(window.x), int(window.y)
        except Exception:
            return
        saved = self.settings()['overlay']
        if x < -10000 or y < -10000 or (saved['x'], saved['y']) == (x, y):  # minimised windows report -32000
            return
        try:
            self.save_settings(dict(overlay=dict(x=x, y=y)))
        except ValueError:
            pass

    def scale_overlay(self, scale):
        """The overlay's corner grip: one size for text and window."""
        if isinstance(scale, bool) or not isinstance(scale, (int, float)):
            raise ValueError('invalid_request')
        scale = round(min(OVERLAY_SCALE[1], max(OVERLAY_SCALE[0], float(scale))), 2)
        return self.save_settings(dict(overlay=dict(scale=scale)))['overlay']['scale']

    def fit_overlay(self, height):
        """The card's height from the page: no invisible window area is left over the game."""
        if isinstance(height, bool) or not isinstance(height, (int, float)):
            raise ValueError('invalid_request')
        self.fit_height = int(min(1600, max(24, height)))
        self.apply_overlay(self.settings())
        return self.fit_height

    def close(self):
        """The main window is closing: the overlay must not keep the app alive."""
        self.stop.set()
        rebuild, self.rebuild = self.rebuild, None
        if rebuild is not None and rebuild.is_alive():
            rebuild.terminate()   # its progress is in files; the next launch carries on
        # Capture has stopped and ended the open runs (market_passive.updating): send them
        # now rather than at the next launch, but never hold the exit for long.
        sender = threading.Thread(target=self.sync.sync_once, daemon=True, name='grind-final-sync')
        sender.start()
        sender.join(timeout=8)
        if self.hotkeys:
            self.hotkeys.stop()
        if self.mouse:
            self.mouse.stop()
        if self.move_timer:
            self.move_timer.cancel()
        window, self.overlay = self.overlay, None
        if window is not None:
            try:
                window.destroy()
            except Exception:
                pass


class OverlayAPI:
    """The only methods the overlay page can call."""
    def __init__(self, service):
        self._service = service

    def state(self):
        live = self._service.live()
        return dict(live=live, settings=self._service.settings(), language=self._service.language(),
                    update=self._service.update_status())

    def update(self):
        """The overlay's update button: the collector window's own "update to vX"."""
        return self._service.request_update()

    def scale(self, value):
        return self._service.scale_overlay(value)

    def fit(self, height):
        return self._service.fit_overlay(height)

    def command(self, action):
        """The overlay's pause / resume and end buttons."""
        if action not in ('toggle', 'end'):
            raise ValueError('invalid_request')
        return self._service.command(action)

    def regions(self, regions):
        """Where the page's buttons and grip are (CSS pixels), for the mouse hook."""
        if self._service.mouse is not None and isinstance(regions, list) and len(regions) <= 32:
            self._service.mouse.pointer.set_regions(regions)
        return True

    def toggle(self, name):
        """The overlay's own switch: spoken warnings (buffs, low HP)."""
        if name not in ('buff_sound',):
            raise ValueError('invalid_request')
        return self._service.save_settings({name: not self._service.settings()[name]})[name]


def overlay_styles(styles, stream=False, click_through=False):
    """Extended window styles of the overlay: never focused and off the taskbar.

    A no-activate window has no taskbar button unless WS_EX_APPWINDOW asks for one. It must
    not be a tool window: OBS and the streaming tools built on it leave those out of their
    window lists, so the overlay could not be added to a stream.

    Stream mode puts it back on the taskbar: tools such as 直播伴侣 list only the windows
    Alt+Tab would show, and a no-activate window is there only with WS_EX_APPWINDOW.

    Click-through (an option): WS_EX_TRANSPARENT sends every click to the window below
    (the game); the overlay's buttons then go unused (the hotkeys still pause and end).
    """
    styles = (styles | WS_EX_LAYERED | WS_EX_NOACTIVATE) & ~WS_EX_TOOLWINDOW
    styles = styles | WS_EX_TRANSPARENT if click_through else styles & ~WS_EX_TRANSPARENT
    return styles | WS_EX_APPWINDOW if stream else styles & ~WS_EX_APPWINDOW


def merge_profiles(current, learned):
    """Learned sections fill only sections that are not confirmed yet: the
    built-in layouts verified on a live session are never replaced by an
    automatic result (an earlier calibrator confirmed mob control as kills)."""
    merged = json.loads(json.dumps(current))
    for key in ('stat', 'snapshot', 'kill', 'spawn', 'pickup', 'buff'):
        new = learned.get(key) or {}
        if new.get('confirmed') and not (merged.get(key) or {}).get('confirmed'):
            if key == 'snapshot' and (merged.get(key) or {}).get('exp') and not new.get('exp'):
                new = dict(new, exp=merged[key]['exp'])
            merged[key] = new
    merged['evidence'] = learned.get('evidence')
    return merged
