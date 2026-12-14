"""The overlay's clicks and drags read from the system mouse (grind_overlay_mouse)."""
import unittest

from grind_overlay_mouse import OverlayPointer, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE

RECT = (1000, 300, 1296, 760)     # physical pixels
REGIONS = [dict(id='pause', x=10, y=400, w=130, h=30), dict(id='end', x=150, y=400, w=130, h=30)]


class OverlayPointerTest(unittest.TestCase):
    def setUp(self):
        self.pointer = OverlayPointer()
        self.pointer.set_regions(REGIONS)

    def send(self, message, x, y, scale=1.0):
        return self.pointer.handle(message, x, y, RECT, scale)

    def test_a_press_outside_the_overlay_goes_to_the_game(self):
        self.assertEqual(self.send(WM_LBUTTONDOWN, 500, 500), (False, []))
        self.assertEqual(self.send(WM_LBUTTONUP, 500, 500), (False, []))

    def test_a_button_is_clicked_when_released_over_it_and_kept_from_the_game(self):
        self.assertEqual(self.send(WM_LBUTTONDOWN, 1050, 715), (True, []))
        self.assertEqual(self.send(WM_MOUSEMOVE, 1052, 716), (False, []))
        self.assertEqual(self.send(WM_LBUTTONUP, 1052, 716), (True, [('click', 'pause')]))

    def test_released_elsewhere_the_button_is_not_clicked(self):
        self.send(WM_LBUTTONDOWN, 1050, 715)
        self.assertEqual(self.send(WM_LBUTTONUP, 1200, 715), (True, []))

    def test_dragging_the_card_moves_the_window_by_the_mouse_in_physical_pixels(self):
        self.assertEqual(self.send(WM_LBUTTONDOWN, 1100, 320, scale=1.5), (True, []))
        self.assertEqual(self.send(WM_MOUSEMOVE, 1102, 321, scale=1.5), (False, []))          # within the slop
        self.assertEqual(self.send(WM_MOUSEMOVE, 980, 260, scale=1.5), (False, [('move', 880, 240)]))
        self.assertEqual(self.send(WM_LBUTTONUP, 980, 260, scale=1.5), (True, [('moved',)]))

    def test_regions_are_in_css_pixels_scaled_to_the_display(self):
        # At 150 %, the pause button (10..140, 400..430 CSS px) is at 15..210, 600..645 physical.
        tall = (1000, 300, 1444, 990)     # the same window at 150 %
        self.assertEqual(self.pointer.hit(tall, 1.5, 1000 + 100, 300 + 620), 'pause')
        self.assertEqual(self.pointer.hit(tall, 1.5, 1000 + 100, 300 + 420), 'card')

    def test_fast_move_and_click_at_fractional_dpi(self):
        for scale in (1.25, 1.5):
            rect = (1000, 300, 1000 + 296*scale, 300 + 460*scale)
            self.pointer.handle(WM_MOUSEMOVE, 0, 0, rect, scale)
            point = (1000 + 120*scale, 300 + 416*scale, rect, scale)
            self.assertEqual(self.pointer.handle(WM_LBUTTONDOWN, *point), (True, []))
            self.assertEqual(self.pointer.handle(WM_LBUTTONUP, *point), (True, [('click', 'pause')]))

    def test_bad_regions_from_the_page_are_dropped(self):
        self.pointer.set_regions([dict(id='x'), 'junk', dict(id='ok', x=0, y=0, w=1, h=1)])
        self.assertEqual([r['id'] for r in self.pointer.regions], ['ok'])



class OverlayMouseTest(unittest.TestCase):
    def test_a_press_and_release_on_a_button_queues_its_click(self):
        from unittest.mock import patch
        from grind_overlay_mouse import OverlayMouse

        class Service:
            overlay_hwnd, overlay = 1, object()
            def settings(self): return dict(overlay=dict(scale=1.0))
        mouse = OverlayMouse(Service())
        mouse.pointer.set_regions(REGIONS)
        with patch.object(mouse, 'window', return_value=(1, RECT, 1.0)):
            self.assertTrue(mouse.on_mouse(WM_LBUTTONDOWN, 1050, 715))     # kept from the game
            self.assertTrue(mouse.on_mouse(WM_LBUTTONUP, 1050, 715))
            self.assertFalse(mouse.on_mouse(WM_LBUTTONDOWN, 10, 10))       # outside: the game's
        self.assertEqual(mouse.jobs.get_nowait(), ('click', 'pause'))

    def test_the_page_buttons_are_passed_on_to_the_hook_process(self):
        from grind_overlay_mouse import OverlayMouse

        class Service:
            overlay_hwnd, overlay = 7, object()
            def settings(self): return dict(overlay=dict(mouse_through=False))
        mouse = OverlayMouse(Service())
        sent = []
        mouse.conn = type('Conn', (), {'send': lambda self, m: sent.append(m)})()
        mouse.pointer.set_regions(REGIONS + ['junk'])
        self.assertEqual(sent, [dict(regions=REGIONS)])
        self.assertEqual(mouse.state(), dict(hwnd=7, through=False))
        Service.overlay = None                                          # closed: no window to hook for
        self.assertEqual(mouse.state(), dict(hwnd=None, through=False))

    def test_clicks_from_the_hook_process_are_run_and_its_end_falls_back_to_a_hook_here(self):
        from unittest.mock import patch
        from grind_overlay_mouse import OverlayMouse

        class Conn:
            def __init__(self): self.left = [['click', 'end'], ['moved'], ['junk'], 'x']
            def recv(self):
                if not self.left:
                    raise EOFError
                return self.left.pop(0)
        mouse = OverlayMouse(object())
        mouse.conn = Conn()
        with patch.object(mouse, 'start_local') as local:
            mouse.listen()
        self.assertEqual([mouse.jobs.get_nowait(), mouse.jobs.get_nowait()], [('click', 'end'), ('moved',)])
        self.assertTrue(mouse.jobs.empty())
        local.assert_called_once()
        mouse.stopping.set()                                            # ended on purpose: no fallback
        mouse.conn = Conn(); mouse.conn.left = []
        with patch.object(mouse, 'start_local') as local:
            mouse.listen()
        local.assert_not_called()


class HookProcessTest(unittest.TestCase):
    """The hook process (hook_main): told where the overlay is, it stays armed while visible."""

    def core(self):
        from unittest.mock import patch
        from grind_overlay_mouse import HookProcessCore
        sent = []
        core = HookProcessCore(sent.append)
        core.update(dict(regions=REGIONS))
        core.update(dict(hwnd=5, through=False))
        found = patch('grind_overlay_mouse.window_of', side_effect=lambda hwnd: (hwnd, RECT, 1.0) if hwnd else None)
        found.start()
        self.addCleanup(found.stop)
        return core, sent

    def test_the_process_hooks_the_whole_time_the_overlay_takes_clicks(self):
        # Installed only near the overlay, a quick move onto a button and click inside one
        # poll would reach the game (review of !7): the process keeps it while the overlay is shown.
        core, _ = self.core()
        self.assertTrue(core.wanted((1100, 500)))                       # on it
        self.assertTrue(core.wanted((400, 500)))                        # elsewhere too
        self.assertTrue(core.wanted(None))
        core.update(dict(hwnd=5, through=True))                         # clicks go through: never
        self.assertFalse(core.wanted((1100, 500)))
        core.on_mouse(WM_LBUTTONDOWN, 1050, 715)                        # (not taken: goes to the game)
        self.assertFalse(core.wanted((1100, 500)))
        core.update(dict(hwnd=None))                                    # overlay closed: never
        self.assertFalse(core.wanted((1100, 500)))

    def test_the_fallback_in_the_collector_hooks_only_near_the_overlay_or_a_held_press(self):
        from unittest.mock import patch
        from grind_overlay_mouse import OverlayMouse

        class Service:
            overlay_hwnd, overlay = 5, object()
            def settings(self): return dict(overlay=dict(mouse_through=False))
        mouse = OverlayMouse(Service())
        mouse.pointer.set_regions(REGIONS)
        with patch('grind_overlay_mouse.window_of', return_value=(5, RECT, 1.0)):
            self.assertTrue(mouse.wanted((1100, 500)))                  # on it
            self.assertTrue(mouse.wanted((1000 - 40, 300 - 40)))        # within ARM_MARGIN
            self.assertFalse(mouse.wanted((400, 500)))                  # playing elsewhere: no hook
            self.assertFalse(mouse.wanted(None))
            mouse.on_mouse(WM_LBUTTONDOWN, 1050, 715)
            self.assertTrue(mouse.wanted((400, 500)))                   # a press held: keep it
            mouse.on_mouse(WM_LBUTTONUP, 400, 500)
            self.assertFalse(mouse.wanted((400, 500)))

    def test_the_process_ends_when_the_pipe_closes_even_before_its_hook_loop_is_ready(self):
        import threading
        from grind_overlay_mouse import HookProcessCore, listen_for_end, quit_thread

        class Conn:
            def __init__(self, left): self.left = left
            def recv(self):
                if not self.left:
                    raise EOFError                                      # the collector ended
                return self.left.pop(0)
        core = HookProcessCore(lambda m: None)
        ended = []
        listen_for_end(Conn([dict(hwnd=9, through=False), dict(regions=REGIONS)]), core, end=ended.append)
        self.assertEqual((core.hwnd, core.pointer.regions, ended), (9, REGIONS, [core]))
        listen_for_end(Conn([None, dict(hwnd=1)]), core, end=ended.append)   # told to stop: the rest unread
        self.assertEqual((core.hwnd, len(ended)), (9, 2))

        # The quit waits for the loop's message queue, then retries a failed post.
        posts, exits = [], []
        def post(thread, message, w, l):
            posts.append((thread, message))
            return len(posts) >= 3
        threading.Timer(0.05, lambda: (setattr(core, 'thread_id', 77), core.ready.set())).start()
        self.assertTrue(quit_thread(core, post=post, exit=exits.append))
        self.assertEqual((posts, exits), ([(77, 0x12)] * 3, []))
        # Never taken: the process exits rather than linger.
        self.assertFalse(quit_thread(core, post=lambda *a: 0, exit=exits.append, tries=2))
        self.assertEqual(exits, [0])

    def test_a_click_is_sent_back_to_the_collector(self):
        core, sent = self.core()
        self.assertTrue(core.on_mouse(WM_LBUTTONDOWN, 1050, 715))
        self.assertTrue(core.on_mouse(WM_LBUTTONUP, 1050, 715))
        self.assertFalse(core.on_mouse(WM_LBUTTONDOWN, 10, 10))
        self.assertEqual(sent, [['click', 'pause']])


if __name__ == '__main__':
    unittest.main()
