"""Offline checks for the desktop receive pipeline. No game process required."""
import json
import random
import tempfile
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from capture_feed import CaptureFeed
from game_transport import LIMIT, PythonStream, Stream, cw_transport
from grind_frames import parse_record
from market_passive import Collector, WindowsSniffer, open_source
from probe_session_crypto import advance, shuffle


class DesktopCapture(unittest.TestCase):
    def test_slow_scanner_never_stalls_other_consumers(self):
        feed = CaptureFeed()
        feed.start()
        first, overflow, stopped, close = feed.subscribe()
        second, good, _, _ = feed.subscribe()
        packet = (('remote', 123, 'local', 456), 'server', 123, 16, b'x')
        for _ in range(first.maxsize + 1):
            feed.publish(packet)
            self.assertIs(second.get_nowait(), packet)
        self.assertTrue(overflow.is_set())
        self.assertFalse(good.is_set())
        close()
        first.get_nowait()
        feed.publish(packet)
        self.assertFalse(first.full())
        feed.stop()
        self.assertTrue(stopped.is_set())
        with self.assertRaises(OSError):
            feed.subscribe()

    def test_scanner_subscriptions_receive_owned_tuples_without_opening_handles(self):
        import channel_state_collector as channel
        import position_state_collector as position
        from scanner_desktop import scanner_modules
        feed = CaptureFeed()
        feed.start()
        modules = scanner_modules('native', feed)
        with tempfile.TemporaryDirectory() as folder, patch.object(channel, 'Sniffer') as driver, \
                patch.object(position, 'Sniffer') as driver2:
            for name, cls in [('channel_capture', channel.ChannelStateCollector),
                              ('position_capture', position.Collector)]:
                ready, stop = threading.Event(), threading.Event()
                packet = (('server', 1, 'client', 2), 'server', 100, 18, b'')
                with patch.object(cls, 'receive_packet', side_effect=lambda p: stop.set()) as receive:
                    worker = threading.Thread(target=modules[name],
                                              args=(Path(folder) / (name+'.json'), stop),
                                              kwargs={'ready_event': ready}, daemon=True)
                    worker.start()
                    try:
                        self.assertTrue(ready.wait(2))
                        feed.publish(packet)
                        self.assertTrue(stop.wait(2))
                        receive.assert_called_once_with(packet)
                    finally:
                        stop.set()
                        worker.join(2)
                    self.assertFalse(worker.is_alive())
            driver.assert_not_called()
            driver2.assert_not_called()

    def test_native_preview_does_not_open_a_driver(self):
        import socket
        import psutil
        address = SimpleNamespace(family=socket.AF_INET, address='192.0.2.1')
        sock = Mock()
        with patch('market_passive.sys.platform', 'win32'), patch('market_passive.ctypes.windll', create=True), \
                patch('native_firewall.ensure_capture_firewall', return_value={}), \
                patch.object(psutil, 'net_if_stats', return_value={'x': SimpleNamespace(isup=True)}), \
                patch.object(psutil, 'net_if_addrs', return_value={'x': [address]}), \
                patch.object(socket, 'SIO_RCVALL', 1, create=True), patch.object(socket, 'RCVALL_OFF', 0, create=True), \
                patch.object(socket, 'socket', return_value=sock), patch('market_passive.Sniffer') as driver:
            with patch('select.select', return_value=([sock], [], [])), \
                    patch('game_transport.tcp_packet', return_value=('key', 'server', 1, 16, b'x')) as parse:
                sock.recv.return_value = bytes([0x45]) + bytes(8) + bytes([6]) + bytes(30)
                source = open_source('native')
                self.assertIsInstance(source, WindowsSniffer)
                self.assertEqual(source.recv_packet()[1][-1], b'x')
                parse.assert_called_once()
                source.close()
            with patch.object(psutil, 'net_if_addrs', return_value={}):
                with self.assertRaises(OSError):
                    open_source('native')
            driver.assert_not_called()

    def test_maintenance_batched_but_stop_flushes(self):
        from market_handoff import save
        with tempfile.TemporaryDirectory() as folder:
            collector = Collector(folder)
            collector.grind = Mock()
            for i in range(100):
                collector.tick(10 + i / 100)
            self.assertEqual(collector.grind.tick.call_count, 5)
            save(collector)
            collector.grind.frames.flush.assert_called_once()

    def test_restore_rejects_oversize_spool(self):
        from market_handoff import spooled
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'spool'
            path.write_bytes(b'\xff' * 4)
            with self.assertRaises(ValueError):
                list(spooled(path))

    def test_frames_and_legacy_controls(self):
        for record in (dict(t=1797331000.001, s='one', h='0000', n=5, c=1, i=3),
                       dict(t=1, a='end'), dict(t='1', s='one', h='01', extra=True)):
            self.assertEqual(parse_record(json.dumps(record).encode()), record)
        with self.assertRaises(ValueError):
            parse_record(b'{bad')


@unittest.skipUnless(cw_transport, 'Build client-rust and add the .pyd folder to PYTHONPATH')
class RustParity(unittest.TestCase):
    def test_fragmentation_wrap_retransmit_and_handoff(self):
        rng = random.Random(281)
        for _ in range(50):
            start = 2**32 - rng.randrange(100)
            data = rng.randbytes(2048)
            pieces = [(i, data[i:i+73]) for i in range(0, len(data), 63)]
            pieces += pieces[::3]
            rng.shuffle(pieces)
            native, reference = Stream(start), PythonStream(start)
            result = bytearray()
            for tick, (at, body) in enumerate(pieces):
                seq = (start + at) & 0xffffffff
                chunk = native.feed(seq, body, tick)
                self.assertEqual(chunk, reference.feed(seq, body, tick))
                self.assertEqual(native.next, reference.next)
                self.assertEqual(native.pending, reference.pending)
                self.assertEqual(native.gap_since, reference.gap_since)
                if tick == 9:
                    native = Stream(reference.next)
                    native.pending = reference.pending
                    native.gap_since = reference.gap_since
                result.extend(chunk)
            self.assertEqual(result, data)

    def test_limits_and_conflicts_do_not_corrupt_stream(self):
        stream = Stream(1)
        stream.feed(3, b'saved', 0)
        for pending in [[(2,b'a'), (2,b'b')], [(LIMIT+1,b'a')], [(0,b'a')], [(1,b'x'*(LIMIT+1))]]:
            with self.assertRaises(ValueError):
                stream.pending = pending
            self.assertEqual(stream.pending, [(2,b'saved')])
        for i in range(511):
            stream.feed(100+i, b'a', 1)
        with self.assertRaises(ValueError):
            stream.feed(611, b'a', 2)
        self.assertEqual(len(stream.pending), 512)

    def test_iv_and_plaintext(self):
        rng = random.Random(7)
        for length in (2, 17, 256, 1456, 65535):
            iv, wire = rng.randbytes(4), rng.randbytes(length)
            self.assertEqual(cw_transport.decode_server(wire, iv, shuffle),
                             (bytes((b-iv[0]) & 255 for b in wire), advance(iv)))
        with self.assertRaises(ValueError):
            cw_transport.decode_server(b'abc', b'', shuffle)
