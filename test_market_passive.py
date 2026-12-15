import struct
import tempfile
import unittest
from unittest import mock

# These fixtures speak the game's numbering before the 2026-11-18 update: no live renumbering.
game_opcodes_off = mock.patch('market_passive.new_game', return_value=False)
import json
from unittest.mock import patch
from pathlib import Path
from market_passive import Stream,Decoder,Collector,packet,SNIFF_RECV_ONLY
from classicworld_codec import frame_header,advance


def raw(seq,data=b'',flags=0x18):
    ip=bytearray(20);ip[0]=0x45;ip[2:4]=struct.pack('!H',40+len(data));ip[9]=6
    ip[12:16]=bytes([44,230,128,74]);ip[16:20]=bytes([192,168,1,5])
    tcp=bytearray(20);struct.pack_into('!HHI',tcp,0,8501,51000,seq);tcp[12]=0x50;tcp[13]=flags
    return bytes(ip+tcp)+data


class PassiveTests(unittest.TestCase):
    def setUp(self):
        import game_transport
        game_transport._syn.clear()
        self.enterContext(patch('game_transport.connections',return_value=frozenset(('44.230.128.74',p,'192.168.1.5',51000) for p in range(8500,9000))))

    def test_inventory_delta_publishes_without_waiting_for_status_tick(self):
        from test_market_inventory import character, update
        from types import SimpleNamespace
        with tempfile.TemporaryDirectory() as folder:
            collector=Collector(folder)
            session=SimpleNamespace(id='stream',observe=lambda plain:None)
            observe=collector.observer(session)
            observe(character())
            path=Path(folder)/'inventory_state.json'
            initial=json.loads(path.read_text(encoding='utf-8'))['holdings']
            observe(update(struct.pack('<BBhH',1,2,2,101)))
            current=json.loads(path.read_text(encoding='utf-8'))['holdings']
            self.assertEqual(current['session'],'stream')
            self.assertGreater(current['revision'],initial['revision'])
            self.assertEqual(next(i['quantity'] for i in current['items'] if i['item_id']==2000001),190)
            with patch.object(collector,'publish_inventory') as publish:
                observe(bytes.fromhex('7e00000001010000000000'))  # Non-money stat update.
                publish.assert_not_called()
            collector.invalidate_inventory('stream')
            self.assertIsNone(json.loads(path.read_text(encoding='utf-8'))['holdings'])

    def test_grind_keeps_each_connection_bag_when_another_enters_a_map(self):
        from test_market_inventory import character, update
        from types import SimpleNamespace
        seen=[]
        with tempfile.TemporaryDirectory() as folder:
            collector=Collector(folder)
            collector.grind=SimpleNamespace(observe=lambda session,plain,inv:seen.append((session,inv)),disconnect=lambda session:None)
            grinding=collector.observer(SimpleNamespace(id='grind',observe=lambda plain:None))
            scanning=collector.observer(SimpleNamespace(id='scan',observe=lambda plain:None))
            grinding(character())
            scanning(character())          # a market scan on another client changes channel
            grinding(update(struct.pack('<BBhH',1,2,2,101)))
            session,inv=seen[-1]
            self.assertEqual((session,inv.session),('grind','grind'))
            self.assertEqual(sum(q for (c,_),(i,q) in inv.slots.items() if i==2000001),190)
            self.assertEqual(collector.inventory.session,'scan')
            collector.invalidate_inventory('grind')
            self.assertNotIn('grind',collector.grind_inventories)

    def test_busy_status_file_does_not_stop_capture_or_retry_every_packet(self):
        with tempfile.TemporaryDirectory() as folder:
            collector=Collector(folder)
            collector.tick(now=10)
            path=Path(folder)/'passive_status.json'
            previous=path.read_bytes()
            with patch.object(Path,'replace',side_effect=PermissionError('reader holds file')) as replace:
                collector.tick(now=13)
                collector.tick(now=13.1)
                collector.tick(now=13.2)
                self.assertEqual(replace.call_count,8)  # Two bounded attempts, four replacements each.
                self.assertEqual(collector.last_status,10)
                self.assertEqual(path.read_bytes(),previous)
            collector.captured=42
            collector.tick(now=16)
            self.assertEqual(json.loads(path.read_text(encoding='utf-8'))['packets'],42)
            self.assertEqual(collector.last_status,16)

    def test_status_writer_uses_unique_temporary_and_recovers_reader_lock(self):
        with tempfile.TemporaryDirectory() as folder:
            collector=Collector(folder)
            target=Path(folder)/'inventory_state.json'
            legacy=target.with_suffix('.json.tmp')
            legacy.write_text('another writer')
            replace=Path.replace
            calls=[]
            def transient(path, dest):
                calls.append(path)
                if len(calls)==1:
                    raise PermissionError('reader still closing')
                return replace(path,dest)
            with patch.object(Path,'replace',transient):
                self.assertTrue(collector.write_status(target,{'holdings':None}))
            self.assertEqual(json.loads(target.read_text(encoding='utf-8')),{'holdings':None})
            self.assertEqual(legacy.read_text(encoding='utf-8'),'another writer')
            self.assertNotEqual(calls[0],legacy)
            self.assertFalse(calls[0].exists())

    def test_native_diagnostics_write_failure_is_nonfatal(self):
        with tempfile.TemporaryDirectory() as folder:
            collector=Collector(folder)
            with patch.object(Path,'open',side_effect=PermissionError('busy')):
                self.assertFalse(collector.write_status(Path(folder)/'native_health.json',{}))

    def test_reordered_duplicate_and_wrap(self):
        stream=Stream(0xfffffffe)
        self.assertEqual(stream.feed(1,b'def',0),b'')
        self.assertEqual(stream.feed(0xfffffffe,b'abc',1),b'abcdef')
        self.assertEqual(stream.feed(0xfffffffe,b'abcdef',2),b'')
        self.assertEqual(stream.next,4)

    def test_overlap_and_bounds(self):
        stream=Stream(10);stream.feed(12,b'cd',0)
        with self.assertRaises(ValueError):stream.feed(13,b'X',1)
        with self.assertRaises(ValueError):stream.feed(2000000,b'X',1)

    def test_fragmented_greeting_and_frames(self):
        output=[];decoder=Decoder(output.append);iv=bytes([1,2,3,4])
        greeting=bytes.fromhex('1300010001000000010030')+b'abcd'+iv+b'zz'
        plains=[b'\x32\x00hello',b'\x01\x00world']
        wire=greeting
        for plain in plains:
            wire+=frame_header(len(plain),iv,False)+bytes((b+iv[0])&255 for b in plain);iv=advance(iv)
        for byte in wire:decoder.feed(bytes([byte]))
        self.assertEqual(output,plains)
        with self.assertRaises(ValueError):decoder.feed(b'\0\0\0\0')

    def test_owner_gate_gap_timeout_and_midstream(self):
        with tempfile.TemporaryDirectory() as tmp:
            collector=Collector(Path(tmp),owner=lambda _:False)
            collector.receive(raw(200,b'private'),0);self.assertFalse(collector.flows)
            collector.receive(raw(100,flags=0x12),1)
            collector.receive(raw(101,b'not game'),2)
            collector.tick(5);self.assertFalse(collector.flows)
            self.assertFalse(list(Path(tmp).glob('raw_shop*')))
            collector=Collector(Path(tmp),owner=lambda _:True)
            collector.receive(raw(100,flags=0x12),1)
            collector.receive(raw(101,bytes.fromhex('1300010001000000010030')+b'abcd'+b'1234'+b'zz'),1.1)
            collector.receive(raw(140,b'gap'),2);collector.tick(13)
            self.assertTrue(next(iter(collector.flows.values()))['failed'])

    def wire(self,iv,plains):
        out=bytearray();boundaries=[]
        for plain in plains:
            boundaries.append(len(out))
            out+=frame_header(len(plain),iv,False)+bytes((b+iv[0])&255 for b in plain);iv=advance(iv)
        return bytes(out),boundaries

    def gapped(self,cut_from,cut_to):
        """Frames seen by a collector whose capture lost bytes [cut_from, cut_to) of the stream."""
        with tempfile.TemporaryDirectory() as tmp:
            collector=Collector(Path(tmp),owner=lambda _:True)
            seen=[]
            collector.observer=lambda session:(lambda plain:seen.append(plain))
            iv=bytes([1,2,3,4])
            plains=[bytes([10+i,0])+bytes(range(i%7,i%7+40+i*3)) for i in range(30)]
            body,bounds=self.wire(iv,plains)
            greeting=bytes.fromhex('1300010001000000010030')+bytes([9,9,9,9])+iv+bytes([8,0])
            stream=greeting+body
            base=101
            collector.receive(raw(100,flags=0x12),1)
            for at in range(0,len(stream),60):
                chunk=stream[at:at+60]
                lo,hi=len(greeting)+cut_from,len(greeting)+cut_to
                kept=[(i,b) for i,b in enumerate(chunk,at) if not lo<=i<hi]
                if not kept:continue
                # Send the surviving bytes of this segment as one or two pieces.
                pieces=[];cur=[]
                for i,b in kept:
                    if cur and i!=cur[-1][0]+1:pieces.append(cur);cur=[]
                    cur.append((i,b))
                pieces.append(cur)
                for piece in pieces:
                    collector.receive(raw(base+piece[0][0],bytes(b for _,b in piece)),1.5)
            collector.tick(20)
            flow=next(iter(collector.flows.values()))
            return plains,bounds,seen,flow

    def test_a_lost_segment_inside_one_frame_drops_only_that_frame(self):
        plains,bounds,seen,flow=self.gapped(0,0)
        self.assertEqual(seen,plains)
        start=bounds[10]+10
        plains,bounds,seen,flow=self.gapped(start,start+20)
        self.assertFalse(flow['failed'])
        self.assertEqual(seen,plains[:10]+plains[11:])

    def test_several_lost_frames_are_found_again_by_their_headers(self):
        plains,bounds,seen,flow=self.gapped(0,0)
        start,end=bounds[8]+5,bounds[13]+7
        plains,bounds,seen,flow=self.gapped(start,end)
        self.assertFalse(flow['failed'])
        self.assertEqual(seen,plains[:8]+plains[14:])

    def test_syn_retransmission_does_not_reset_and_new_syn_does(self):
        with tempfile.TemporaryDirectory() as tmp:
            collector=Collector(Path(tmp),owner=lambda _:True)
            collector.receive(raw(100,flags=0x12),1);flow=next(iter(collector.flows.values()))
            collector.receive(raw(100,flags=0x12),2)
            self.assertIs(flow,next(iter(collector.flows.values())))
            collector.receive(raw(300,flags=0x12),3)
            self.assertIsNot(flow,next(iter(collector.flows.values())))

    def test_packet_validation_and_read_only_flags(self):
        self.assertEqual(SNIFF_RECV_ONLY,5)
        self.assertEqual(packet(raw(10,b'hi'))[3],b'hi')
        self.assertIsNone(packet(raw(10)[:25]))

    def test_expanded_game_ports_and_non_game_exclusion(self):
        for port in (8500,8599,8600,8913,8999):
            data=bytearray(raw(10,b'hi'));struct.pack_into('!H',data,20,port)
            self.assertEqual(packet(data)[0][1],port)
        for port in (443,8499,9000,58880):
            data=bytearray(raw(10,b'hi'));struct.pack_into('!H',data,20,port)
            self.assertIsNone(packet(data))

    def test_status_reports_protocol_activity_and_shop_freshness(self):
        import json
        from unittest.mock import Mock
        with tempfile.TemporaryDirectory() as tmp:
            collector=Collector(Path(tmp));session=Mock()
            collector.observer(session)(b'\x77\x05payload')
            collector.event('shop_list',item_count=1)
            collector.tick(10)
            status=json.loads((Path(tmp)/'passive_status.json').read_text(encoding='utf-8'))
            self.assertEqual(status['capture_ports'],'game-process-owned TCP')
            self.assertEqual(status['message_counts']['0x577'],1)
            self.assertIsNotNone(status['last_shop_at'])

    def test_delayed_owner_lookup_decodes_buffer_without_more_packets(self):
        with tempfile.TemporaryDirectory() as tmp:
            ready=[False];collector=Collector(Path(tmp),owner=lambda _:ready[0])
            greeting=bytes.fromhex('1300010001000000010030')+b'abcd'+b'1234'+b'zz'
            collector.receive(raw(100,flags=0x12),1)
            collector.receive(raw(101,greeting),1.1)
            ready[0]=True;collector.tick(1.5)
            self.assertEqual(next(iter(collector.flows.values()))['decoder'].iv,b'1234')

    def test_unused_opcode_map_and_observer_error_do_not_break_transport(self):
        from unittest.mock import Mock
        with tempfile.TemporaryDirectory() as tmp:
            collector=Collector(Path(tmp));session=Mock()
            observe=collector.observer(session)
            observe(b'\x32\0invalid encrypted mapping')
            session.observe.assert_not_called()
            session.observe.side_effect=ValueError('Malformed single observation')
            observe(b'\x77\x05bad shop')
            self.assertIsNone(session.pending_open)
            session.observe.side_effect=None
            observe(b'\x3a\x02next sign')
            self.assertEqual(session.observe.call_count,2)


if __name__=='__main__':unittest.main()


class WindowsNativeTests(unittest.TestCase):
    def test_native_backend_can_receive_position_packets_without_broadening_default_capture(self):
        import market_passive
        from unittest.mock import Mock
        outgoing = bytearray(raw(1))
        struct.pack_into('!HH', outgoing, 20, 51000, 8501)
        outgoing = bytes(outgoing)
        self.assertIsNone(packet(outgoing), 'ordinary market capture remains inbound only')
        sniffer = object.__new__(market_passive.WindowsSniffer)
        stream = Mock()
        stream.recv.side_effect = [b'not an IP packet', outgoing]
        sniffer.sockets, sniffer.handle = [stream], True
        import queue
        sniffer.local_error, sniffer.local_packets = None, queue.Queue()
        sniffer.accept = lambda value: value == outgoing
        for key in ('received_datagrams', 'matched_datagrams', 'tcp_datagrams', 'game_outbound_datagrams'):
            setattr(sniffer, key, 0)
        with patch('select.select', return_value=([stream], [], [])):
            self.assertEqual(sniffer.recv(), outgoing)
        self.assertEqual(sniffer.matched_datagrams, 1)
        stream.send.assert_not_called()
        stream.sendto.assert_not_called()

    def test_native_backend_uses_only_receive_operations_and_closes_interfaces(self):
        import socket
        from types import SimpleNamespace
        from unittest.mock import Mock,patch
        import market_passive
        stream=Mock()
        addresses={'test':[SimpleNamespace(family=socket.AF_INET,address='192.0.2.10')]}
        with patch('market_passive.native_receiver', return_value=None), patch('native_firewall.ensure_capture_firewall',return_value={'state':'existing'}),patch('psutil.net_if_addrs',return_value=addresses),patch('psutil.net_if_stats',return_value={'test':SimpleNamespace(isup=True)}),patch('socket.socket',return_value=stream),patch.object(market_passive.ctypes.windll.shell32,'IsUserAnAdmin',return_value=True):
            with patch.object(market_passive, 'Sniffer') as local:
                local.return_value.recv_packet.side_effect=OSError('test receiver closed')
                sniffer=market_passive.WindowsSniffer()
            stream.bind.assert_called_once_with(('192.0.2.10',0))
            stream.ioctl.assert_called_with(socket.SIO_RCVALL,getattr(socket,'RCVALL_IPLEVEL',3))
            stream.send.assert_not_called();stream.sendto.assert_not_called();stream.connect.assert_not_called()
            sniffer.close();stream.close.assert_called_once();self.assertIsNone(sniffer.handle)


class LocalCaptureDegradeTests(unittest.TestCase):
    """WinDivert problems must leave native receive-only capture running."""
    def native(self, local, sockets=True):
        import socket
        from contextlib import ExitStack
        from types import SimpleNamespace
        from unittest.mock import Mock
        import psutil  # Import before faking the platform name.
        import market_passive
        stream = Mock()
        addresses = {'test': [SimpleNamespace(family=socket.AF_INET, address='192.0.2.10')]} if sockets else {}
        with ExitStack() as stack:
            stack.enter_context(patch.object(market_passive.sys, 'platform', 'win32'))
            windll = stack.enter_context(patch.object(market_passive.ctypes, 'windll', create=True))
            windll.shell32.IsUserAnAdmin.return_value = True
            stack.enter_context(patch('market_passive.native_receiver', return_value=None))
            stack.enter_context(patch('native_firewall.ensure_capture_firewall', return_value={'state': 'existing'}))
            stack.enter_context(patch('psutil.net_if_addrs', return_value=addresses))
            stack.enter_context(patch('psutil.net_if_stats', return_value={'test': SimpleNamespace(isup=True)}))
            stack.enter_context(patch('socket.socket', return_value=stream))
            stack.enter_context(patch.object(socket, 'SIO_RCVALL', 1, create=True))
            stack.enter_context(patch.object(market_passive, 'Sniffer', local))
            sniffer = market_passive.WindowsSniffer(accept=lambda value: True)
        self.addCleanup(self.close, sniffer)
        return sniffer, stream

    def close(self, sniffer):
        import socket
        with patch.object(socket, 'SIO_RCVALL', 1, create=True), patch.object(socket, 'RCVALL_OFF', 0, create=True):
            sniffer.close()

    def native_recv(self, sniffer, stream, packet_bytes):
        stream.recv.return_value = packet_bytes
        with patch('select.select', return_value=([stream], [], [])):
            return sniffer.recv()

    def test_driver_open_failure_keeps_native_capture(self):
        import market_passive
        local = unittest.mock.Mock(side_effect=OSError('WinDivert64.sys quarantined'))
        sniffer, stream = self.native(local)
        self.assertEqual(sniffer.degraded, market_passive.LOCAL_UNAVAILABLE)
        self.assertEqual(self.native_recv(sniffer, stream, raw(1)), raw(1))
        stream.send.assert_not_called(); stream.sendto.assert_not_called()

    def test_driver_open_failure_without_native_interfaces_still_fails(self):
        local = unittest.mock.Mock(side_effect=OSError('driver missing'))
        with self.assertRaises(OSError):
            self.native(local, sockets=False)

    def test_runtime_driver_error_degrades_without_raising(self):
        import time
        import market_passive
        local = unittest.mock.Mock()
        local.return_value.recv.side_effect = OSError('WinDivertRecv failed')
        sniffer, stream = self.native(local)
        sniffer.local_thread.join(timeout=2)
        self.assertEqual(self.native_recv(sniffer, stream, raw(2)), raw(2))
        self.assertEqual(sniffer.degraded, market_passive.LOCAL_UNAVAILABLE)
        local.return_value.close.assert_called()
        # Later reads keep using native capture without re-raising the old error.
        self.assertEqual(self.native_recv(sniffer, stream, raw(3)), raw(3))

    def test_local_queue_overflow_drops_copies_without_stopping(self):
        import threading
        release = threading.Event()
        def packets():
            for _ in range(8192 + 5):
                yield raw(4)
            release.wait(5)
            while True:
                yield OSError('closed')
        source = packets()
        def recv():
            value = next(source)
            if isinstance(value, Exception): raise value
            return value
        local = unittest.mock.Mock()
        local.return_value.recv.side_effect = recv
        sniffer, stream = self.native(local)
        for _ in range(100):
            if sniffer.local_dropped == 5: break
            import time; time.sleep(.02)
        self.assertEqual(sniffer.local_dropped, 5)
        self.assertIsNone(sniffer.local_error)
        self.assertIsNone(sniffer.degraded)
        self.assertEqual(sniffer.recv(), raw(4))
        sniffer.handle = None; release.set()

    def test_status_reports_reason_when_local_capture_is_unavailable(self):
        import threading
        import market_passive
        class Fake:
            mode = 'windows-raw-receive-only'
            degraded = market_passive.LOCAL_UNAVAILABLE
            sockets = [object()]; received_datagrams = matched_datagrams = tcp_datagrams = 0
            game_outbound_datagrams = local_dropped = 0
            def __init__(self): self.handle = True; self.closed = threading.Event()
            def recv_packet(self):
                self.closed.wait(5); raise OSError('Capture closed')
            def close(self): self.handle = None; self.closed.set()
        with tempfile.TemporaryDirectory() as folder, \
             patch.object(market_passive, 'WindowsSniffer', Fake), \
             patch('game_transport.connected', return_value=True):
            market_passive.run(folder, seconds=1, backend='windows')
            status = json.loads((Path(folder)/'passive_status.json').read_text(encoding='utf-8'))
            self.assertEqual(status['capture_warning'], market_passive.LOCAL_UNAVAILABLE)
            native = json.loads((Path(folder)/'native_health.json').read_text(encoding='utf-8'))
            self.assertEqual(native['local_capture'], market_passive.LOCAL_UNAVAILABLE)
            events = [json.loads(line) for line in (Path(folder)/'passive_events.jsonl').read_text(encoding='utf-8').splitlines()]
            self.assertIn(dict(event='capture_degraded', reason=market_passive.LOCAL_UNAVAILABLE),
                          [dict(event=e['event'], reason=e.get('reason')) for e in events if e['event'] == 'capture_degraded'])


def setUpModule():
    game_opcodes_off.start()


def tearDownModule():
    game_opcodes_off.stop()
