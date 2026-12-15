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
        with patch('market_passive.native_receiver', return_value=None), patch('market_passive.sys.platform', 'win32'), patch('market_passive.ctypes.windll', create=True), \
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

    def test_ipv6_handoff_maximum(self):
        from market_handoff import spooled
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'spool'
            raw = b'\x60\0\0\0\xff\xff' + bytes(65535 + 34)
            path.write_bytes(len(raw).to_bytes(4, 'little') + raw)
            self.assertEqual(list(spooled(path)), [raw])
            path.write_bytes(len(raw).to_bytes(4, 'little') + bytes(len(raw)))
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

    def test_gzip_members_and_command_offsets(self):
        import gzip
        import game_opcodes
        from grind_replay import replay_rows
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'recording.gz'
            current = (json.dumps(dict(t=2, s='a', h='aAFF', n=game_opcodes.LATEST)) + '\n').encode()
            command = b'{"a":"pause","t":3}\n'
            legacy = b'{"t":4,"h":"00","s":"b"}\n'
            path.write_bytes(gzip.compress(current+command) + gzip.compress(legacy+current[:-1]))
            rows = list(replay_rows(path, float('inf')))
            self.assertEqual([r[0] for r in rows], [len(current), len(current+command), len(current+command+legacy)])
            self.assertEqual(rows[0][2], b'\xaa\xff')
            self.assertEqual(rows[1][1:], (command, None))
            self.assertEqual(rows[2][1:], (legacy, None))
            self.assertEqual(list(replay_rows(path, len(current+command)-1)), rows[:1])
            path.write_bytes(gzip.compress(current)[:-5])
            with self.assertRaises((OSError, EOFError)):
                list(replay_rows(path, float('inf')))

    def test_header_matches_standalone_tools(self):
        from game_transport import _tcp_header
        rng = random.Random(23)
        for _ in range(2000):
            length = rng.randrange(40, 300)
            raw = bytearray(rng.randbytes(length))
            if rng.randrange(2):
                raw[0], raw[9] = 0x45, 6
                raw[2:4] = length.to_bytes(2, 'big')
                raw[6:8] = bytes(2)
            else:
                raw[0], raw[6] = 0x60, 6
                raw[4:6] = (length-40).to_bytes(2, 'big')
            raw = bytes(raw)
            self.assertEqual(cw_transport.tcp_header(raw), _tcp_header(raw))

    def test_client_boundaries_and_strict_resync(self):
        from classicworld_codec import AES_KEY, aes_payload, frame_header
        from market_frames import ClientDecoder
        rng = random.Random(33)
        iv = b'abcd'
        for size in (2, 15, 16, 17, 1455, 1456, 1457, 2916, 2917, 65535):
            plain = rng.randbytes(size)
            wire = frame_header(size, iv) + aes_payload(plain, iv)
            got = []
            decoder = ClientDecoder(iv, got.append)
            for at in range(0, len(wire), 41):
                decoder.feed(wire[at:at+41])
            self.assertEqual(got, [plain])
            self.assertEqual(decoder.iv, advance(iv))
            self.assertIsNone(cw_transport.read_frame(wire[:-1], iv, shuffle, AES_KEY))
            self.assertIsNone(cw_transport.alignment(wire, iv, shuffle, True, 64))
            both = b'junk' + wire + frame_header(2, advance(iv))
            self.assertEqual(cw_transport.alignment(both, iv, shuffle, True, 64), (4, 0, iv))
            self.assertIsNone(cw_transport.alignment(both, iv, shuffle, True, 64, 3))

    @unittest.skipUnless(hasattr(cw_transport, 'Receiver'), 'Windows receiver')
    def test_native_receive_dual_stack_rebind_and_client(self):
        import struct
        from market_passive import native_datagram
        from ipaddress import IPv6Address
        flow = ('2001:db8::1', 8501, '::1', 41001)
        v6 = IPv6Address
        seg = struct.pack('!HHIIBBHHH', flow[3], flow[1], 18, 0, 0x50, 16, 0, 0, 0) + b'client'
        row = seg, '::1', '::1'
        src = Mock()
        src.status.side_effect = [(1,0,0,1,10049,1), (0,0,0,1,10049,2), (0,1,1,0,0,3)]
        src.poll.side_effect = [None, row]
        with patch('market_passive.native_receiver', return_value=src), \
                patch('market_passive.ctypes.windll', create=True), \
                patch('native_firewall.ensure_capture_firewall', return_value={}), \
                patch('market_passive.Sniffer') as driver, \
                patch('game_transport.connections', return_value={flow}):
            source = open_source('native')
            raw, parsed = source.recv_packet()
            self.assertEqual(parsed, (flow, 'client', 18, 16, b'client'))
            self.assertEqual(source.native_status[:3], (0,1,1))
            self.assertEqual(source.game_outbound_datagrams, 1)
            self.assertEqual(raw[24:40], v6(flow[0]).packed)
            self.assertEqual(native_datagram((raw, '::1', '::1')), raw)
            self.assertIsNone(native_datagram((seg, '::1', '2001:db8::2')))
            source.close()
            driver.assert_not_called()

    def test_grind_parity_against_reference(self):
        import grind_protocol as gp
        rng = random.Random(902)
        for size in (0, 7, 11, 15, 115, 118, 123, 126, 134, 157, 159, 219, 220):
            for op, func in ((gp.LEAVE, gp.leave), (gp.DROP, gp.drop)):
                data = bytearray(rng.randbytes(size))
                if size >= 7:
                    data[:3] = op.to_bytes(2, 'little') + b'\0'
                    data[6] = {7:1, 11:2, 15:5}.get(size, 0)
                if size >= 115:
                    data[8] = int(size in (115, 118))
                    data[21:25] = (1000010).to_bytes(4, 'little')
                actual = func(data)
                with patch.object(gp, 'cw_transport', None):
                    self.assertEqual(actual, func(data))
        for size in (1, 2, 4, 8):
            msg = b'~\0\0\0\0' + (1<<18).to_bytes(4,'little') + bytes([255])*size + bytes(2)
            self.assertEqual(gp.parse_stat(msg, {'18':size}), {18:(1<<(size*8))-1})
            self.assertIsNone(gp.parse_stat(msg[:-1], {18:size}))
            self.assertIsNone(gp.parse_stat(msg, {}))


class EquipmentBatch(unittest.TestCase):
    @staticmethod
    def piece(slot, bits):
        import struct
        body = bytearray(132 + bits * 2)
        struct.pack_into('<BBhBIB', body, 0, 0, 1, slot, 1, 1000000 + slot, 0)
        body[18:22] = bytes([255])*4
        struct.pack_into('<I', body, 23, (1<<bits)-1)
        struct.pack_into('<IBB', body, 27 + bits*2, 0x40001, 6, 255)
        return bytes(body)

    def test_batch_atomic_and_exact(self):
        from market_inventory import Inventory, equipment_ends
        body = b''.join(self.piece(i, n) for i, n in enumerate([3,2,1,1,1], 1))
        self.assertEqual(equipment_ends(body,5,24),[138,274,408,542,676])
        inv = Inventory()
        inv.slots, inv.equipment, inv.worn = {(2,1):(2000001,5)}, {}, {}
        inv.capacities = (24,)*5
        header = bytes([114,0,1,0,5,0,0,0,0])
        for bad in (body[:-1], body + b'x', body[:138] + self.piece(1,2) + body[274:],
                    body[:275] + b'\x06' + body[276:], body[:32] + bytes(4) + body[36:],
                    body[:23] + b'\xff' * 4 + body[27:]):
            with self.assertRaises(ValueError):
                inv.update(header + bad)
            self.assertEqual(inv.equipment, {})
        inv.update(header + body)
        self.assertEqual([r['item_id'] for r in inv.equipment.values()],list(range(1000001,1000006)))
        self.assertEqual(inv.slots, {(2,1):(2000001,5)})
