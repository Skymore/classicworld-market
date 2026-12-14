"""The overlay's buttons and drag-to-move, read from the system mouse.

While the game is in front it confines the mouse to its window and can hold the
mouse capture, so clicks on the overlay (a no-activate WebView2 window on top)
often never reach the page: the buttons did nothing and dragging stuttered
(2026-11-15). A low-level mouse hook sees every click wherever it goes. A left
press inside the overlay is kept from the game and handled here:

- on a button the page reported (`regions`, CSS pixels): the page clicks it when
  the button is released over it;
- anywhere else on the card: dragging moves the window (SetWindowPos, physical
  pixels, so display scaling cannot make it drift).

Mouse movement is never held back; only the press and release are kept from the game.

Every mouse event on the whole desktop waits for a low-level hook to return, so the hook
must answer at once. Run on a thread of the collector, it waited for Python's lock while
capture, pricing and uploads held it, and the whole system's pointer stuttered (2026-12-07,
a friend's logs and Yukang's own machine). So, since v0.8.27:

- the hook runs in a small process of its own (hook_main), above normal priority, with
  nothing else in it: no other thread there wants Python's lock, so it answers at once;
- it is installed only while the overlay is shown and takes clicks, and taken off while
  the overlay is closed or lets clicks through (mouse_through), checked every ARM_POLL_MS.
  The process keeps it installed the whole time the overlay is shown: installing it only
  near the overlay would let a quick move onto a button and click, inside one poll, reach
  the game (review of !7, 2026-12-11).

The collector tells the process where the overlay is (its window and the page's buttons)
and gets clicks and the end of a drag back; the drag itself is moved in the process. If the
process cannot start or dies, the hook runs on a thread here as before; there it competes
for the lock again, so it is installed only while the pointer is within ARM_MARGIN of the
overlay (or a press on it is held), which keeps play elsewhere free of it at the cost of
that rare quick click.

The process ends when the collector says so or the pipe closes (the collector ended, even
by a crash). The hook thread's message queue exists before its thread ID is shared, so the
quit message cannot be lost; if it still cannot be posted, the process exits outright.
"""
import ctypes
import json
import queue
import threading
import time

WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP = 0x0200, 0x0201, 0x0202
WH_MOUSE_LL = 14
MOVE_SLOP = 3            # physical pixels before a press on the card starts a drag
ARM_MARGIN = 48          # fallback only: pixels around the overlay within which the hook is installed
ARM_POLL_MS = 30         # how often the overlay (and, in the fallback, the pointer) is checked
WM_TIMER, WM_QUIT, WM_USER = 0x0113, 0x0012, 0x0400


class OverlayPointer:
    """Hit testing and drag state, free of Windows calls (tested directly)."""

    def __init__(self):
        self.regions = []    # [{id, x, y, w, h}] in CSS pixels, relative to the window
        self.press = None    # what the current press started on

    def set_regions(self, regions):
        clean = []
        for r in regions or []:
            try:
                clean.append(dict(id=str(r['id']), x=float(r['x']), y=float(r['y']), w=float(r['w']), h=float(r['h'])))
            except (KeyError, TypeError, ValueError):
                continue
        self.regions = clean

    def hit(self, rect, scale, x, y):
        left, top, right, bottom = rect
        if not (left <= x < right and top <= y < bottom):
            return None
        cx, cy = (x - left) / scale, (y - top) / scale
        for r in self.regions:
            if r['x'] <= cx < r['x'] + r['w'] and r['y'] <= cy < r['y'] + r['h']:
                return r['id']
        return 'card'

    def handle(self, message, x, y, rect, scale):
        """(keep from the game, [actions]). Actions: ('click', id), ('move', left, top), ('moved',)."""
        if message == WM_LBUTTONDOWN:
            target = None if rect is None else self.hit(rect, scale, x, y)
            if target is None:
                self.press = None
                return False, []
            self.press = dict(target=target, x=x, y=y, left=rect[0], top=rect[1], dragging=False)
            return True, []
        press = self.press
        if press is None:
            return False, []
        if message == WM_MOUSEMOVE:
            dx, dy = x - press['x'], y - press['y']
            if press['target'] == 'card':
                if press['dragging'] or abs(dx) > MOVE_SLOP or abs(dy) > MOVE_SLOP:
                    press['dragging'] = True
                    return False, [('move', press['left'] + dx, press['top'] + dy)]
            return False, []
        if message == WM_LBUTTONUP:
            self.press = None
            if press['target'] == 'card':
                return True, [('moved',)] if press['dragging'] else []
            released = None if rect is None else self.hit(rect, scale, x, y)
            return True, [('click', press['target'])] if released == press['target'] else []
        return False, []


class MouseCore:
    """What a press, move or release means for the overlay, and when the hook is needed.
    Subclasses say where the overlay is (window) and where clicks go (emit)."""

    near_only = True   # install the hook only near the overlay (the fallback in the collector)

    def __init__(self):
        self.pointer = OverlayPointer()
        self.thread_id = None
        self.ready = threading.Event()   # set once the hook thread can receive WM_QUIT

    def window(self):
        """(hwnd, rect, display scale) of the overlay taking clicks, else None."""
        raise NotImplementedError

    def emit(self, action):
        raise NotImplementedError

    def wanted(self, cursor):
        """Whether the hook should be installed with the pointer at `cursor` (physical pixels):
        a press on the overlay is held, or the overlay is shown and takes clicks (near_only:
        and the pointer is within ARM_MARGIN of it)."""
        if self.pointer.press is not None:
            return True
        found = self.window()
        if found is None:
            return False
        if not self.near_only:
            return True
        if cursor is None:
            return False
        left, top, right, bottom = found[1]
        x, y = cursor
        return left - ARM_MARGIN <= x < right + ARM_MARGIN and top - ARM_MARGIN <= y < bottom + ARM_MARGIN

    def on_mouse(self, message, x, y):
        found = self.window() if message == WM_LBUTTONDOWN or self.pointer.press else None
        if message == WM_LBUTTONDOWN and found is None:
            return False
        hwnd, rect, scale = found if found else (None, None, 1.0)
        keep, actions = self.pointer.handle(message, x, y, rect, scale)
        for action in actions:
            if action[0] == 'move' and hwnd:
                # In the hook thread: immediate, smooth.
                ctypes.windll.user32.SetWindowPos(ctypes.c_void_p(hwnd), None, int(action[1]), int(action[2]), 0, 0,
                                                  0x4000 | 0x0001 | 0x0004 | 0x0010)   # ASYNCWINDOWPOS: never wait for the UI
            else:
                self.emit(action)
        return keep


def window_of(hwnd):
    """(hwnd, rect, display scale) of a visible window, else None."""
    user = ctypes.windll.user32
    if not hwnd or not user.IsWindowVisible(ctypes.c_void_p(hwnd)):
        return None
    rect = (ctypes.c_long * 4)()
    if not user.GetWindowRect(ctypes.c_void_p(hwnd), rect):
        return None
    try:
        dpi = user.GetDpiForWindow(ctypes.c_void_p(hwnd)) or 96
    except AttributeError:
        dpi = 96
    return hwnd, tuple(rect), dpi / 96


def run_hook(core):
    """The hook's message loop on this thread, until WM_QUIT: every ARM_POLL_MS install the
    hook if core.wanted(pointer position), remove it if not."""
    from ctypes import wintypes
    user, kernel = ctypes.windll.user32, ctypes.windll.kernel32
    # A thread's message queue is made by its first message call: make it before sharing the
    # thread ID, or a WM_QUIT posted in between (the collector quit at once) would be lost.
    peek = wintypes.MSG()
    user.PeekMessageW(ctypes.byref(peek), None, WM_USER, WM_USER, 0)   # PM_NOREMOVE
    core.thread_id = kernel.GetCurrentThreadId()
    core.ready.set()

    class MSLLHOOKSTRUCT(ctypes.Structure):
        _fields_ = [('x', ctypes.c_long), ('y', ctypes.c_long), ('mouseData', wintypes.DWORD),
                    ('flags', wintypes.DWORD), ('time', wintypes.DWORD), ('extra', ctypes.c_size_t)]

    HOOKPROC = ctypes.WINFUNCTYPE(ctypes.c_ssize_t, ctypes.c_int, wintypes.WPARAM, wintypes.LPARAM)
    user.CallNextHookEx.argtypes = [ctypes.c_void_p, ctypes.c_int, wintypes.WPARAM, wintypes.LPARAM]
    user.CallNextHookEx.restype = ctypes.c_ssize_t
    user.SetWindowsHookExW.argtypes = [ctypes.c_int, HOOKPROC, ctypes.c_void_p, wintypes.DWORD]
    user.SetWindowsHookExW.restype = ctypes.c_void_p
    # 64-bit handles: without these types the module handle is cut to 32 bits and the
    # hook is refused (v0.7.71-72: "Overlay mouse hook unavailable", buttons dead).
    kernel.GetModuleHandleW.argtypes = [ctypes.c_wchar_p]
    kernel.GetModuleHandleW.restype = ctypes.c_void_p
    user.UnhookWindowsHookEx.argtypes = [ctypes.c_void_p]
    user.SetTimer.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint, ctypes.c_void_p]
    user.SetTimer.restype = ctypes.c_size_t
    hook = None

    def proc(code, wparam, lparam):
        if code == 0 and wparam in (WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP):
            try:
                info = ctypes.cast(lparam, ctypes.POINTER(MSLLHOOKSTRUCT)).contents
                if not info.flags & 1 and core.on_mouse(wparam, info.x, info.y):   # not injected
                    return 1
            except Exception:
                pass
        return user.CallNextHookEx(hook, code, wparam, lparam)

    callback = HOOKPROC(proc)
    module = kernel.GetModuleHandleW(None)
    point = wintypes.POINT()
    failed = False
    user.SetTimer(None, 0, ARM_POLL_MS, None)    # WM_TIMER to this thread's queue
    message = wintypes.MSG()
    try:
        while user.GetMessageW(ctypes.byref(message), None, 0, 0) > 0:
            if message.message != WM_TIMER:
                continue
            try:
                cursor = (point.x, point.y) if user.GetCursorPos(ctypes.byref(point)) else None
                want = core.wanted(cursor)
            except Exception:
                want = False
            if want and hook is None and not failed:
                hook = user.SetWindowsHookExW(WH_MOUSE_LL, callback, module, 0)
                if not hook:
                    hook, failed = None, True   # reported once; the buttons stay dead as before
                    print(f'Overlay mouse hook unavailable ({kernel.GetLastError()}).', flush=True)
            elif not want and hook is not None:
                user.UnhookWindowsHookEx(ctypes.c_void_p(hook))
                hook = None
    finally:
        if hook is not None:
            user.UnhookWindowsHookEx(ctypes.c_void_p(hook))


class HookProcessCore(MouseCore):
    """The hook process's side: the overlay window and mouse_through as the collector last
    said, clicks and finished drags sent back over the pipe. Nothing else runs here, so the
    hook stays installed while the overlay is shown (near_only False)."""

    near_only = False

    def __init__(self, send):
        super().__init__()
        self.send = send
        self.hwnd = None
        self.through = False

    def update(self, message):
        """A message from the collector: {'hwnd', 'through'} or {'regions'}."""
        if 'regions' in message:
            self.pointer.set_regions(message['regions'])
        if 'hwnd' in message:
            self.hwnd = message['hwnd'] or None
            self.through = bool(message.get('through'))

    def window(self):
        if self.through:
            return None   # clicks go through to the game
        return window_of(self.hwnd)

    def emit(self, action):
        try:
            self.send(list(action))
        except (OSError, EOFError, ValueError):
            pass


def raise_priority():
    """Above normal: the hook answers before the game's next mouse message is due."""
    try:
        kernel = ctypes.windll.kernel32
        kernel.GetCurrentProcess.restype = ctypes.c_void_p
        kernel.SetPriorityClass.argtypes = [ctypes.c_void_p, ctypes.c_uint]
        kernel.SetPriorityClass(kernel.GetCurrentProcess(), 0x8000)   # ABOVE_NORMAL_PRIORITY_CLASS
    except Exception:
        pass


def match_dpi():
    """Per-monitor aware like the collector's windows, so window rectangles are in the same
    physical pixels as the hook's pointer positions."""
    user = ctypes.windll.user32
    try:
        user.SetProcessDpiAwarenessContext.argtypes = [ctypes.c_void_p]
        if user.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4)):   # PER_MONITOR_AWARE_V2
            return
    except AttributeError:
        pass
    try:
        user.SetProcessDPIAware()
    except AttributeError:
        pass


def quit_thread(core, post=None, exit=None, tries=50):
    """Stop core's hook loop: wait (up to 5 s) until it can take WM_QUIT, post it, and retry
    while posting fails; if it never takes it, end the process (exit) rather than linger."""
    import os
    post = post or ctypes.windll.user32.PostThreadMessageW
    exit = exit or os._exit
    if core.ready.wait(5):
        for _ in range(tries):
            if post(core.thread_id, WM_QUIT, 0, 0):
                return True
            time.sleep(0.02)
    exit(0)
    return False


def listen_for_end(conn, core, end=None):
    """The hook process's pipe: the collector's updates until it says to stop (None) or the
    pipe closes, then end the hook loop."""
    try:
        while True:
            message = conn.recv()
            if message is None:
                break
            if isinstance(message, dict):
                core.update(message)
    except (EOFError, OSError):
        pass
    (end or quit_thread)(core)


def hook_main(conn):
    """The hook process (multiprocessing spawn target). Ends when the collector says so or
    its end of the pipe closes (the collector ended, however)."""
    raise_priority()
    match_dpi()
    core = HookProcessCore(conn.send)
    threading.Thread(target=listen_for_end, args=(conn, core), daemon=True, name='overlay-mouse-pipe').start()
    run_hook(core)


def check_hook_process():
    """Exercise frozen spawn, queue creation and shutdown with no overlay."""
    import multiprocessing
    ctx = multiprocessing.get_context('spawn')
    parent, child = ctx.Pipe()
    with parent, child:
        process = ctx.Process(target=hook_main, args=(child,), daemon=True)
        process.start()
        child.close()
        parent.send(None)
        process.join(10)
        if process.is_alive():
            process.terminate()
            process.join(2)
            raise RuntimeError('Mouse process did not exit')
        if process.exitcode != 0:
            raise RuntimeError('Mouse process failed')


class RemotePointer(OverlayPointer):
    """The page's buttons, kept here and passed on to the hook process."""

    def __init__(self, mouse):
        super().__init__()
        self.mouse = mouse

    def set_regions(self, regions):
        super().set_regions(regions)
        self.mouse.tell(dict(regions=self.regions))


class OverlayMouse(MouseCore):
    """The overlay's clicks and drags, from a mouse hook in a process of its own (hook_main);
    on a thread here if that process cannot run. Actions run on a worker thread."""

    def __init__(self, service):
        super().__init__()
        self.service = service
        self.pointer = RemotePointer(self)
        self.jobs = queue.Queue()
        self.conn = None
        self.process = None
        self.lock = threading.Lock()
        self.stopping = threading.Event()
        self.local = False   # the hook runs on a thread here

    def start(self):
        threading.Thread(target=self.work, daemon=True, name='grind-overlay-actions').start()
        try:
            self.spawn()
        except Exception as error:
            print(f'Overlay mouse process unavailable ({type(error).__name__}); hooking here.', flush=True)
            self.start_local()

    def spawn(self):
        import multiprocessing
        context = multiprocessing.get_context('spawn')
        mine, theirs = context.Pipe()
        process = context.Process(target=hook_main, args=(theirs,), daemon=True, name='grind-overlay-mouse')
        process.start()
        theirs.close()
        self.conn, self.process = mine, process
        self.tell(dict(regions=self.pointer.regions))
        threading.Thread(target=self.listen, daemon=True, name='grind-overlay-mouse-pipe').start()
        threading.Thread(target=self.watch, daemon=True, name='grind-overlay-mouse-state').start()

    def start_local(self):
        if self.local or self.stopping.is_set():
            return
        self.local = True
        threading.Thread(target=run_hook, args=(self,), daemon=True, name='grind-overlay-mouse').start()

    def tell(self, message):
        """Send to the hook process (nothing while there is none)."""
        conn = self.conn
        if conn is None:
            return
        with self.lock:
            try:
                conn.send(message)
            except (OSError, EOFError, ValueError):
                pass

    def state(self):
        """What the hook process needs of the overlay: its window, and whether it lets clicks through."""
        hwnd = self.service.overlay_hwnd if self.service.overlay is not None else None
        through = bool((self.service.settings().get('overlay') or {}).get('mouse_through'))
        return dict(hwnd=hwnd, through=through)

    def watch(self):
        """Pass on the overlay's window and mouse_through whenever they change."""
        last = None
        while not self.stopping.is_set():
            try:
                now = self.state()
            except Exception:
                now = last
            if now != last:
                last = now
                self.tell(now)
            self.stopping.wait(0.1)

    def listen(self):
        """Clicks and finished drags from the hook process; if it dies, hook here instead."""
        try:
            while True:
                action = self.conn.recv()
                if isinstance(action, list) and action and action[0] in ('click', 'moved'):
                    self.jobs.put(tuple(action))
        except (EOFError, OSError):
            pass
        if not self.stopping.is_set():
            print('Overlay mouse process ended; hooking here.', flush=True)
            self.conn = None
            self.start_local()

    def stop(self):
        self.stopping.set()
        self.tell(None)
        if self.local and self.ready.wait(1):
            ctypes.windll.user32.PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0)
        self.jobs.put(None)

    # The hook on a thread here (fallback): the overlay as the collector has it.
    def window(self):
        hwnd = self.service.overlay_hwnd
        if not hwnd or self.service.overlay is None:
            return None
        if (self.service.settings().get('overlay') or {}).get('mouse_through'):
            return None   # clicks go through to the game
        return window_of(hwnd)

    def emit(self, action):
        self.jobs.put(action)

    def work(self):
        while True:
            action = self.jobs.get()
            if action is None:
                return
            try:
                if action[0] == 'click' and self.service.overlay is not None:
                    self.service.overlay.evaluate_js(f'window.__overlayPress && window.__overlayPress({json.dumps(action[1])})')
                elif action[0] == 'moved':
                    self.service.overlay_moved()
            except Exception as error:
                print(f'Overlay action failed ({type(error).__name__}).', flush=True)
