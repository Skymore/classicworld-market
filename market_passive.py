"""Receive-only Windows collector. No network forwarding or packet send API."""
import ctypes
import json
import os
import queue
import sys
import threading
import time
import uuid
from pathlib import Path
from capture_feed import BACKENDS
from game_transport import Stream, LIMIT, cw_transport
from receive_source import Sniffer, SNIFF_RECV_ONLY
from market_frames import Decoder, ClientDecoder
from market_proxy import Session
from market_inventory import Inventory

# Shown when the WinDivert copy is unavailable and only native capture runs.
LOCAL_UNAVAILABLE = '驱动补充采集不可用，正在使用 Windows 原生采集'


def packet(raw):
    from game_transport import tcp_packet
    parsed = tcp_packet(raw)
    if parsed and parsed[1] == 'server':
        connection, _, sequence, flags, data = parsed
        return connection, sequence, flags, data
    return None


def game_packet(raw):
    """Either direction of a game connection (the grind tracker reads both)."""
    from game_transport import tcp_packet
    return tcp_packet(raw) is not None


def game_owner(connection):
    from game_transport import game_owner as owns
    return owns(connection)


def grind_tracker(folder,config=None,stop=None):
    """The grind tracker for this capture folder; None if it cannot start.

    It only reads frames the collector already decoded. Its failures are
    printed and disable it; they never stop capture."""
    try:
        from grind_pricing import Prices,site_fetch
        from grind_tracker import Tracker
        fetch=None
        endpoint=(config or {}).get('endpoint','')
        if config and config.get('token') and (endpoint=='https://mxd.ruit.me' or endpoint.startswith('http://127.0.0.1:')):
            from shared_client import upload_opener
            fetch=site_fetch(config,upload_opener)
        prices=Prices(Path(folder)/'grind'/'prices.json',fetch)
        if stop is not None:prices.start(stop)
        return Tracker(folder,prices)
    except Exception as error:
        print(json.dumps(dict(time=time.time(),event='grind_unavailable',error=type(error).__name__,detail=str(error)[:200])),flush=True)
        return None


from game_opcodes import new_game, normalize


class Collector:
    market_only=True
    def __init__(self,folder,owner=game_owner,on_event=None,config=None,stop=None):
        self.folder=Path(folder);self.folder.mkdir(parents=True,exist_ok=True)
        self.owner=owner;self.flows={};self.ignored=0;self.captured=0;self.last_status=0;self.message_counts={};self.last_shop_at=None
        self.last_status_attempt=0
        self.next_grind_tick=0
        self._status_warnings={}
        self.on_event=on_event
        self.inventory=Inventory()
        # Grind tracking keeps one inventory per connection: the shared one above
        # follows whichever connection entered a map last (a market scan on a
        # second client would otherwise steal it from the grinding character).
        self.grind_inventories={}
        # Live messages come from the updated game: renumber them (game_opcodes). Tests that
        # feed the old numbering turn this off.
        self.renumber=new_game(time.time())
        self.grind=grind_tracker(self.folder,config,stop)
        if self.grind is not None:self.grind.renumber_client=self.renumber
    def grind_call(self,name,*args):
        if self.grind is None:return
        try:getattr(self.grind,name)(*args)
        except Exception as error:
            print(json.dumps(dict(time=time.time(),event='grind_disabled',where=name,error=type(error).__name__,detail=str(error)[:200])),flush=True)
            self.grind=None
    def write_status(self, path, state):
        """UI diagnostics are best effort; file readers must not stop capture."""
        temporary=path.with_name(path.name+'.'+uuid.uuid4().hex+'.tmp')
        try:
            with temporary.open('w',encoding='utf-8') as out:
                json.dump(state,out);out.flush();os.fsync(out.fileno())
            for attempt in range(4):
                try:
                    temporary.replace(path)
                    break
                except PermissionError:
                    if attempt == 3:
                        raise
                    time.sleep(.01)
            self._status_warnings.pop(path.name,None)
            return True
        except OSError as error:
            now=time.monotonic()
            if now-self._status_warnings.get(path.name,-float('inf'))>=60:
                self._status_warnings[path.name]=now
                print(json.dumps(dict(time=time.time(),event='status_write_deferred',
                    file=path.name,error=type(error).__name__,winerror=getattr(error,'winerror',None))),flush=True)
            return False
        finally:
            try:
                temporary.unlink(missing_ok=True)
            except OSError:
                pass
    def event(self,kind,**fields):
        entry=dict(time=time.time(),event=kind,**fields)
        if kind=='shop_list':self.last_shop_at=entry['time']
        if kind=='map_location':self.last_location=fields.get('location');self.last_map_at=entry['time']
        path=self.folder/'passive_events.jsonl'
        if path.exists() and path.stat().st_size>4*LIMIT:
            path.replace(self.folder/'passive_events.previous.jsonl')
        with path.open('a',encoding='utf-8') as out:out.write(json.dumps(entry,ensure_ascii=False)+'\n')
        print(json.dumps(entry,ensure_ascii=True),flush=True)
        if kind=='shop_list' and self.on_event:
            try:
                self.on_event(dict(type='captured',file=fields.get('file'),items=fields.get('item_count')))
            except Exception as error:
                print(f'Capture statistics unavailable ({type(error).__name__}).',flush=True)
    def check_owner(self,key,flow,now):
        if flow['decoder'] is None and now>=flow['check'] and len(flow['buffer'])>=21:
            flow['check']=now+0.2
            if self.owner(key):
                if flow['buffer'][:11].hex() != '1300010001000000010030':
                    flow['failed'] = True
                    flow['buffer'].clear()
                    return
                session=Session(self,None,None,None,None,key[0],key[1])
                flow['session']=session.id
                flow['session_object']=session  # Saved by market_handoff across an update.
                self.grind_call('connection',session.id,key)
                self.invalidate_inventory()
                flow['decoder']=Decoder(self.observer(session))
                self.event('game_flow_detected',session=session.id)
                flow['decoder'].feed(flow['buffer']);flow['buffer'].clear()
    def publish_inventory(self):
        return self.write_status(self.folder/'inventory_state.json',
                                 dict(alive_at=int(time.time()), holdings=self.inventory.view()))

    def invalidate_inventory(self, session=None):
        self.inventory.invalidate(session)
        self.publish_inventory()
        if session is not None:
            self.grind_inventories.pop(session,None)
            self.grind_call('disconnect',session)

    def observer(self,session):
        def observe(plain):
            # The updated game's numbering -> the one every parser reads (game_opcodes).
            if self.renumber:plain=normalize(plain)
            revision = self.inventory.revision
            self.inventory.observe(plain, session.id)
            if self.inventory.revision != revision:
                # Publish the actual stream delta now, not on the 2 s status tick.
                self.publish_inventory()
            if self.grind is not None:
                own=self.grind_inventories.get(session.id)
                if own is None:own=self.grind_inventories[session.id]=Inventory()
                own.observe(plain, session.id)
                self.grind_call('observe',session.id,plain,own)
            # Mapping tables are for active client requests, never needed here.
            opcode=int.from_bytes(plain[:2],'little')
            label=hex(opcode)
            if label in self.message_counts or len(self.message_counts)<256:
                self.message_counts[label]=self.message_counts.get(label,0)+1
            # Roster completion needs the ordered stream, including unexpected
            # frames that invalidate an incomplete initialization envelope.
            if opcode == 0x32:
                session.roster.reset()
                return
            try:session.observe(plain)
            except OSError:
                if self.on_event:
                    self.on_event(dict(type='storage_error'))
                raise
            except Exception as error:
                session.roster.reset()
                session.pending_open=None;session.pending_raw_path=None
                if opcode in (0x1a6,0x1a9):session.market_location=None
                self.event('observation_rejected',opcode=opcode,reason=str(error))
        return observe
    def receive_client(self,key,seq,flags,data,now):
        """Client-to-server copy of a decoded game flow, for the grind tracker only.

        Any failure stops client decoding of that flow; the server stream,
        inventory and market capture never depend on it."""
        flow=self.flows.get(key)
        if flow is None or flow.get('client_failed') or self.grind is None:return
        try:
            stream=flow.get('client_stream')
            if stream is None:
                if flags&2 and not flags&16:syn=seq
                else:
                    from game_transport import handshake
                    syn=handshake(key).get('client')
                if syn is None:flow['client_failed']=True;return
                stream=flow['client_stream']=Stream(syn+1);flow['client_buffer']=bytearray()
            ordered=stream.feed((seq+bool(flags&2))&0xffffffff,data,now)
            decoder=flow.get('client_decoder')
            if decoder is None:
                flow['client_buffer'].extend(ordered)
                if len(flow['client_buffer'])>LIMIT:raise ValueError('Client buffer limit')
                server=flow.get('decoder')
                if server is None or server.civ is None or not flow.get('session'):return
                session=flow['session']
                decoder=flow['client_decoder']=ClientDecoder(server.civ,lambda plain:self.grind_call('observe_client',session,plain))
                ordered,flow['client_buffer']=bytes(flow['client_buffer']),bytearray()
            decoder.feed(ordered)
        except Exception as error:
            flow['client_failed']=True;flow.pop('client_buffer',None)
            self.event('client_decode_stopped',reason=str(error)[:120])

    def receive(self,raw,now=None):
        from game_transport import tcp_packet
        parsed = tcp_packet(raw)
        if parsed:
            self.receive_packet(parsed, now)

    def receive_packet(self, parsed, now=None):
        now = time.monotonic() if now is None else now
        key, direction, seq, flags, data = parsed
        if direction == 'client':
            self.receive_client(key, seq, flags, data, now)
            return
        self.captured += 1
        flow=self.flows.get(key)
        syn = None
        if flags & 0x12 == 0x12:
            if flow and flow['syn'] == seq:
                return  # SYN retransmit must not reset IV.
            syn = seq
        elif flow is None and not flags & 2:
            from game_transport import handshake
            syn = handshake(key).get('server')
        if syn is not None:
            retired = self.flows.pop(key, None)
            if len(self.flows) >= 64:
                retired = self.flows.pop(next(iter(self.flows)))
            if retired and retired.get('session'):
                self.invalidate_inventory(retired['session'])
            flow = dict(syn=syn, stream=Stream(syn+1), decoder=None, buffer=bytearray(),
                        created=now, last=now, check=0, failed=False)
            self.flows[key] = flow
        if not flow:self.ignored+=1;return
        flow['last']=now
        if flags&4:
            if flow.get('session'): self.invalidate_inventory(flow['session'])
            self.flows.pop(key,None);return
        if flow['failed']:
            if flags & 1: self.flows.pop(key, None)
            return
        try:
            ordered=flow['stream'].feed((seq+bool(flags&2))&0xffffffff,data,now)
            if flow['decoder'] is None:
                flow['buffer'].extend(ordered)
                if len(flow['buffer'])>LIMIT:raise ValueError('Pending owner buffer limit')
                self.check_owner(key,flow,now)
            else:flow['decoder'].feed(ordered)
        except Exception as error:
            self.fail(flow,str(error))
        if flags&1:
            if flow.get('session'): self.invalidate_inventory(flow['session'])
            if flow['stream'].pending or (flow['decoder'] and flow['decoder'].buf):self.fail(flow,'Incomplete stream on close')
            self.flows.pop(key,None)
    def recover(self,flow):
        """Skip a gap the capture will never fill (it is receive-only: the game
        got those bytes, a retransmission will not come) instead of giving up
        the connection. The market bag snapshot may have missed a change, so it
        is dropped until the next full one; the grind run carries on."""
        skipped=self.skip_gap(flow['stream'],flow['decoder'])
        if skipped is None:
            return False
        missing,lost=skipped
        session=flow.get('session')
        if session:
            self.inventory.invalidate(session);self.publish_inventory()
            obj=flow.get('session_object')
            if obj is not None and getattr(obj,'roster',None) is not None:obj.roster.reset()
        self.event('stream_resynced',session=session,missing_bytes=missing,lost_frames=lost)
        return True
    @staticmethod
    def skip_gap(stream,decoder):
        """(missing bytes, lost frames) once `decoder` is aligned after the
        stream's first gap, or None (nothing changes) when it cannot be."""
        if decoder is None or decoder.iv is None:return None
        pending = stream.pending
        if not pending:return None
        missing=pending[0][0];data=bytearray();end=missing;used=0
        for offset,chunk in pending:
            if offset>end:break
            if offset+len(chunk)>end:data.extend(chunk[end-offset:]);end=offset+len(chunk)
            used+=1
        saved=(bytearray(decoder.buf),decoder.iv,decoder.frames)
        try:
            lost=decoder.resync(missing,bytes(data))
        except Exception:
            decoder.buf,decoder.iv,decoder.frames=saved
            return None
        if lost is None:
            return None
        stream.next=(stream.next+end)&0xffffffff
        stream.pending=[(pos-end,chunk) for pos,chunk in pending[used:]]
        stream.gap_since=time.monotonic() if used < len(pending) else None
        return missing,lost
    def fail(self,flow,reason):
        self.invalidate_inventory(flow.get('session'))
        flow['failed']=True;flow['buffer'].clear();flow['stream'].pending=[]
        if flow['decoder']:flow['decoder'].buf.clear()
        flow['client_failed'] = True
        for field in ('client_buffer', 'client_stream', 'client_decoder'):
            flow.pop(field, None)
        self.event('reconnect_required',reason=reason)
    def tick(self,now=None):
        now=time.monotonic() if now is None else now
        # Frame handling stays synchronous. Batch recording, configuration and
        # UI maintenance independently of packet rate. Handoff still flushes.
        if now >= self.next_grind_tick:
            self.next_grind_tick = now + .2
            self.grind_call('tick')
        for key,flow in list(self.flows.items()):
            if not flow['failed']:
                try:self.check_owner(key,flow,now)
                except Exception as error:self.fail(flow,str(error))
            if flow['decoder'] is None and now-flow['created']>3:
                self.flows.pop(key,None);continue
            if now-flow['last']>600:
                if flow.get('session'): self.invalidate_inventory(flow['session'])
                self.flows.pop(key,None);continue
            gap=flow['stream'].gap_since
            if not flow['failed'] and gap is not None and now-gap>10 and not self.recover(flow):
                self.fail(flow,'TCP gap timeout')
            client=flow.get('client_stream')
            if client is not None and not flow.get('client_failed') and client.gap_since is not None and now-client.gap_since>10:
                skipped=self.skip_gap(client,flow.get('client_decoder'))
                if skipped is None:
                    flow['client_failed']=True;flow.pop('client_buffer',None)
                else:
                    self.event('client_stream_resynced',session=flow.get('session'),missing_bytes=skipped[0],lost_frames=skipped[1])
        if now-self.last_status_attempt>2:
            self.last_status_attempt=now
            self.publish_inventory()
            state=dict(time=time.time(),mode=getattr(self,'mode','windivert-sniff-recv-only'),packets=self.captured,
                waiting_for_handshake=self.ignored,connections=len(self.flows),
                decoding=sum(bool(f['decoder'] and f['decoder'].iv and not f['failed']) for f in self.flows.values()),
                failed=sum(f['failed'] for f in self.flows.values()),
                frames=sum(f['decoder'].frames for f in self.flows.values() if f['decoder']),
                message_counts=self.message_counts,last_shop_at=self.last_shop_at,
                capture_ports='game-process-owned TCP',
                health_state=getattr(self,'health_state',None),
                capture_warning=getattr(self,'capture_warning',None),
                location=getattr(self,'last_location',None),last_map_at=getattr(self,'last_map_at',None))
            status=self.folder/'passive_status.json'
            if self.write_status(status,state):self.last_status=now


def native_receiver():
    return cw_transport.Receiver() if cw_transport else None


def native_datagram(row):
    """Resolve headerless IPv6 only against current game-owned endpoints."""
    raw, local, sender = row
    if not local:
        return raw
    if (len(raw) >= 60 and raw[0] >> 4 == 6 and
            int.from_bytes(raw[4:6], 'big') + 40 == len(raw)):
        return raw
    if len(raw) < 20 or not 20 <= (raw[12] >> 4)*4 <= len(raw):
        return None
    from game_transport import connections
    flows = connections(connecting=True, force=bool(raw[13] & 2))
    return cw_transport.restore_v6(raw, local, sender, list(flows)) if flows else None


class WindowsSniffer:
    """Receive IP copies through Winsock; never bind any send/injection API."""
    mode='windows-raw-receive-only'
    def __init__(self, accept=game_packet, *, native_only=False):
        import socket,ipaddress
        import psutil
        if sys.platform!='win32':raise RuntimeError('Windows is required')
        if not ctypes.windll.shell32.IsUserAnAdmin():raise PermissionError('Run collector as administrator')
        from native_firewall import ensure_capture_firewall
        firewall=ensure_capture_firewall()
        print(json.dumps(dict(event='firewall_ready',**firewall)),flush=True)
        self.sockets=[];self.handle=True;self.accept=accept
        self.received_datagrams=0;self.matched_datagrams=0
        self.tcp_datagrams=0;self.game_outbound_datagrams=0
        self.receiver = native_receiver()
        self.native_status = None
        if self.receiver is not None:
            self.native_status = self.receiver.status()
        else:
            # Compatibility for unfrozen Python tools without a compiled extension.
            stats=psutil.net_if_stats()
            for name,addresses in psutil.net_if_addrs().items():
                if not stats.get(name) or not stats[name].isup:continue
                for address in addresses:
                    if address.family!=socket.AF_INET:continue
                    ip=ipaddress.ip_address(address.address)
                    if ip.is_loopback or ip.is_link_local or ip.is_unspecified:continue
                    sock=None
                    try:
                        sock=socket.socket(socket.AF_INET,socket.SOCK_RAW,socket.IPPROTO_IP)
                        sock.bind((str(ip),0));sock.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,4*1024*1024)
                        sock.ioctl(socket.SIO_RCVALL,getattr(socket,'RCVALL_IPLEVEL',3))
                        self.sockets.append(sock)
                    except OSError:
                        if sock:sock.close()
        self.local_packets=queue.Queue(maxsize=8192)
        self.local_error=None;self.local_sniffer=None;self.degraded=None;self.local_dropped=0
        if native_only:
            self.mode = 'windows-native-dual-stack' if self.receiver is not None else 'windows-native-ipv4'
            if not self.available():
                raise OSError('No accessible native IP capture interface')
            return
        try:
            self.local_sniffer=Sniffer('tcp')
        except Exception as error:
            # Antivirus or another WinDivert version can block the driver.
            # Continue receiving on every interface that accepted a raw binding.
            if not self.available():
                self.close()
                raise
            self.degrade(error)
            return
        def receive_local():
            try:
                while self.handle is not None:
                    if self.accept is game_packet:
                        raw = self.local_sniffer.recv_packet()
                    else:
                        raw = self.local_sniffer.recv()
                        if not self.accept(raw):
                            continue
                    if self.handle is not None:
                        # A dropped copy shows up as a TCP gap on that flow only.
                        try:self.local_packets.put_nowait(raw)
                        except queue.Full:self.local_dropped+=1
            except Exception as error:
                if self.handle is not None:self.local_error=error
        self.local_thread=threading.Thread(target=receive_local,daemon=True)
        self.local_thread.start()
    def available(self):
        return bool(self.sockets or self.native_status and sum(self.native_status[:2]))

    def degrade(self,error):
        """Stop only the WinDivert copy; native receive keeps running."""
        self.degraded=LOCAL_UNAVAILABLE
        if self.local_sniffer:
            try:self.local_sniffer.close()
            except Exception:pass
        print(json.dumps(dict(event='local_capture_unavailable',error=type(error).__name__,
            winerror=getattr(error,'winerror',None))),flush=True)
    def recv(self):
        result = self.recv_packet()
        return result[0] if self.accept is game_packet else result

    def recv_packet(self):
        import select
        while self.handle is not None:
            if self.local_error:
                error,self.local_error=self.local_error,None
                if not self.available() and self.receiver is None:raise error
                self.degrade(error)
            try:
                raw=self.local_packets.get_nowait()
                if self.accept is game_packet and raw[1][1] == 'client':
                    self.game_outbound_datagrams += 1
                self.received_datagrams+=1
                self.matched_datagrams+=1
                self.tcp_datagrams+=1
                return raw
            except queue.Empty:pass
            receiver = getattr(self, 'receiver', None)
            if receiver is not None:
                row = receiver.poll()
                self.native_status = receiver.status()
                if row is None:
                    continue
                raw = native_datagram(row)
                if raw is None:
                    continue
                datagrams = (raw,)
            elif self.sockets:
                ready, _, _ = select.select(self.sockets, [], [], .05)
                datagrams = (sock.recv(65535) for sock in ready)
            else:
                time.sleep(.05)
                continue
            for raw in datagrams:
                parsed=None
                self.received_datagrams+=1
                if len(raw)>=40 and ((raw[0]>>4==4 and raw[9]==6) or raw[0]>>4==6):
                    self.tcp_datagrams+=1
                    from game_transport import tcp_packet
                    parsed=tcp_packet(raw)
                    if parsed and parsed[1]=='client':
                        self.game_outbound_datagrams+=1
                # Only game-process-owned flows proceed to the protocol decoder.
                if self.accept is game_packet:
                    if parsed is not None:
                        self.matched_datagrams += 1
                        return raw, parsed
                elif self.accept(raw):
                    self.matched_datagrams += 1
                    return raw
        raise OSError('Capture closed')
    def close(self):
        import socket
        self.handle=None
        # The receive thread holds the final reference only until poll returns.
        self.receiver=None
        if getattr(self,'local_sniffer',None):self.local_sniffer.close()
        if getattr(self,'local_thread',None):self.local_thread.join(timeout=2)
        for sock in self.sockets:
            try:sock.ioctl(socket.SIO_RCVALL,socket.RCVALL_OFF)
            except OSError:pass
            sock.close()
        self.sockets=[]


def capture_health(collector,game_connected,elapsed):
    active=list(collector.flows.values())
    decoding=any(f['decoder'] and f['decoder'].iv and not f['failed'] for f in active)
    if decoding:
        if collector.last_shop_at:
            return 'capturing','Shop items recorded / 已记录摊位商品；Uploaded 才表示上传确认。'
        return 'connected','Game stream decoded / 游戏连接解析正常，请手动打开摊位。'
    if any(f['failed'] for f in active):
        return 'parse_error','Reconnect game / 解析中断，请切换频道或重新登录。'
    if game_connected is False:
        return 'no_game','Waiting for MapleStory / 尚无游戏频道连接，请启动游戏并切换频道。'
    if collector.captured:
        return 'handshake','Inbound received; reconnect game / 已收到入站包，请切换频道以读取握手。'
    if elapsed>=15 and game_connected:
        return 'no_inbound','No inbound game packets / 游戏已连接但未收到入站包；请检查代理或防火墙策略，不要关闭安全防护。'
    return 'waiting','Waiting for inbound game packets / 正在检查游戏入站收包。'


def updating(folder):
    """Whether this capture stops for an update restart (collector_update writes 'restarting'
    just before it stops capture); otherwise the collector is closing for good."""
    try:
        status=json.loads((Path(folder).parent/'update-status.json').read_text(encoding='utf-8'))
        return status.get('state')=='restarting' and time.time()-float(status.get('at') or 0)<=120
    except (OSError,ValueError,TypeError):
        return False


def open_source(backend):
    if backend not in BACKENDS:
        raise ValueError('Capture backend not available in this build')
    if backend == 'native':
        return WindowsSniffer(native_only=True)
    if backend == 'windows':
        return WindowsSniffer()
    return Sniffer()


def run(folder, seconds=0, backend=BACKENDS[0], stop_event=None, on_event=None, config=None, feed=None):
    sniffer = open_source(backend)
    grind_stop = threading.Event()
    try:
        collector = Collector(folder, on_event=on_event, config=config, stop=grind_stop)
    except BaseException:
        grind_stop.set()
        sniffer.close()
        raise
    collector.mode = getattr(sniffer, "mode", "windivert-sniff-recv-only")
    packets = queue.Queue(maxsize=8192)
    overflow = threading.Event()
    failed = []

    def receive():
        try:
            while sniffer.handle is not None:
                _, parsed = sniffer.recv_packet()
                if feed is not None:
                    feed.publish(parsed)
                try:
                    packets.put_nowait(parsed)
                except queue.Full:
                    overflow.set()
        except Exception as error:
            # Shutdown must not block on a full queue.
            failed.append(error)
        finally:
            if feed is not None:
                feed.stop()

    if feed is not None:
        feed.start()
    thread=threading.Thread(target=receive,daemon=True);thread.start();started=time.monotonic()
    last_health_check=0;health_state=None
    try:
        collector.event('capture_started',mode=collector.mode,message='Restoring capture / 正在恢复采集状态。')
        try:
            from market_handoff import resume
            resume(collector)
        except Exception as error:
            collector.event('handoff_failed',reason=type(error).__name__)
        while (not seconds or time.monotonic()-started<seconds) and not (stop_event and stop_event.is_set()):
            if overflow.is_set():
                for flow in collector.flows.values():collector.fail(flow,'Local capture queue overflow')
                overflow.clear()
            try:
                if failed:raise failed[0]
                collector.receive_packet(packets.get(timeout=0.2))
            except queue.Empty:pass
            now=time.monotonic()
            if backend!='windivert' and now-last_health_check>=5:
                last_health_check=now
                import psutil
                try:
                    from game_transport import connected
                    game_connected=connected()
                except (OSError,psutil.Error):game_connected=None
                state,message=capture_health(collector,game_connected,now-started)
                collector.health_state=state
                if state!=health_state:
                    collector.event('capture_health',state=state,message=message)
                    health_state=state
                warning=getattr(sniffer,'degraded',None)
                if warning!=getattr(collector,'capture_warning',None):
                    collector.capture_warning=warning
                    collector.event('capture_degraded',reason=warning)
            previous_status=collector.last_status
            collector.tick()
            if backend!='windivert' and collector.last_status!=previous_status:
                diagnostic=collector.folder/'native_health.json'
                status = getattr(sniffer, 'native_status', None)
                native = dict(zip(('ipv4', 'ipv6', 'loopback', 'bind_failures', 'last_error', 'changes'), status or ()))
                collector.write_status(diagnostic,dict(time=time.time(),reader_alive=thread.is_alive(),
                    interfaces=native,sockets=sum(status[:2]) if status else len(sniffer.sockets),received_datagrams=sniffer.received_datagrams,
                    matched_datagrams=sniffer.matched_datagrams,tcp_datagrams=sniffer.tcp_datagrams,
                    game_outbound_datagrams=sniffer.game_outbound_datagrams,
                    local_capture='disabled' if backend=='native' else sniffer.degraded or 'ok',local_dropped=sniffer.local_dropped))
    finally:
        sniffer.close();thread.join(timeout=2)
        grind_stop.set()
        try:
            from market_handoff import save
            save(collector)
        except Exception as error:
            collector.event('handoff_failed',reason=type(error).__name__)
        collector.inventory.invalidate()
        collector.write_status(collector.folder/'inventory_state.json', dict(alive_at=int(time.time()), holdings=None))
        if updating(collector.folder):
            collector.grind_call('persist')   # the updated collector carries the runs on
        else:
            collector.grind_call('end_all',time.time())
        collector.event('capture_stopped')


if __name__=='__main__':
    import argparse
    parser=argparse.ArgumentParser();parser.add_argument('--folder',type=Path,required=True)
    parser.add_argument('--seconds',type=int,default=0);parser.add_argument('--backend',choices=BACKENDS,default=BACKENDS[0]);args=parser.parse_args()
    try:run(args.folder,args.seconds,args.backend)
    except KeyboardInterrupt:pass
