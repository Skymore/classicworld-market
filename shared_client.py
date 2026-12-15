"""Windows collector: passive packet copies plus structured HTTPS uploads."""
import argparse
import io
from email.utils import formatdate
import asyncio
import getpass
import json
import os
import sqlite3
import ssl
import sys
import threading
import time
import subprocess
import urllib.request
import urllib.error
from pathlib import Path
from shared_protocol import from_snapshot
from market_location import LocationTimeline, FollowingTimeline
from collector_capture_index import CaptureIndex, scan as scan_candidates, upload_candidate
from collector_update import VERSION
import truststore
from collector_http import RequestSession, request_json, network_diagnostic
from collector_recovery import retry_delay
from collector_network import HTTPHandler, HTTPSHandler
from collector_upload_diagnostics import rejection


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self,*args,**kwargs):return None


def upload_opener():
    # Use the operating system's trusted roots, including managed Windows roots.
    opener = urllib.request.build_opener(NoRedirect, HTTPHandler,
        HTTPSHandler(context=truststore.SSLContext(ssl.PROTOCOL_TLS_CLIENT)))
    opener.addheaders = [('User-Agent',
        'ClassicWorldCollector/0.2 (+https://github.com/Skymore/classicworld-market)')]
    return opener


def ensure_identity(config_path,endpoint='https://mxd.ruit.me'):
    if config_path.exists():return json.loads(config_path.read_text(encoding='utf-8'))
    if endpoint!='https://mxd.ruit.me' and not endpoint.startswith('http://127.0.0.1:'):
        raise ValueError('Unsupported registration endpoint')
    request=urllib.request.Request(endpoint+'/api/v1/register',data=b'{}',
        headers={'Content-Type':'application/json'},method='POST')
    with upload_opener().open(request,timeout=20) as response:config=json.load(response)
    if not isinstance(config.get('token'),str) or len(config['token'])<30 or not config.get('member_id'):
        raise ValueError('Invalid registration response')
    config['endpoint']=endpoint
    config_path.parent.mkdir(parents=True,exist_ok=True)
    # Exclusive creation prevents simultaneous launches from replacing an identity.
    try:
        with config_path.open('x',encoding='utf-8') as f:json.dump(config,f)
    except FileExistsError:return json.loads(config_path.read_text(encoding='utf-8'))
    if os.name=='nt':
        import subprocess
        subprocess.run(['icacls',str(config_path),'/inheritance:r','/grant:r',getpass.getuser()+':F'],capture_output=True,check=True,
            creationflags=subprocess.CREATE_NO_WINDOW)
    return config


# Retries share the server's 120/min per-collector upload quota with live
# captures, so they get a small rolling budget and a few attempts per record.
RETRY_ATTEMPTS = 3
RETRY_PER_MINUTE = 10
RETRY_PER_HOUR = 60
UPLOAD_WINDOW = 30 * 86400
# Kept locally, never uploaded again and not counted as pending.
FINAL_STATES = ('rejected_final', 'rejected_clock', 'rejected_409', 'rejected_413')
# Shop observations per /observations/batch request (the service accepts 25).
# The per-collector limit counts requests, so one request per snapshot capped
# a collector at ~120 snapshots a minute (2026-11-17: a 45k backlog).
BATCH_SIZE = 25
BATCH_BYTES = 2 * 1024 * 1024
BATCH_TIMEOUT = 30
# Without new captures the uploader wakes this often (it used to be 5 s).
IDLE_PASS_SECONDS = 30
# Endpoints that answered 404/405 for the batch route (an older service).
_batch_unsupported = set()


def upload_failure_event(error):
    # Upload-ledger failures do not imply capture files cannot be written.
    # The capture writer reports its own storage_error when that actually fails.
    diagnostic = dict(getattr(error, 'request_diagnostic', None) or network_diagnostic(error))
    if isinstance(error, sqlite3.Error):
        diagnostic.update(sqlite_code=getattr(error, 'sqlite_errorcode', None),
                          sqlite_name=getattr(error, 'sqlite_errorname', None))
    if isinstance(error, urllib.error.HTTPError):diagnostic['http_status'] = error.code
    return dict(type='upload_error', diagnostic=diagnostic,
                route=getattr(error, 'upload_route', None))


def upload_once(folder, config, ledger, endpoint=None, stop=None, on_event=None, index=None, timeline=None):
    destination=(endpoint or config['endpoint']).rstrip('/')
    if destination!='https://mxd.ruit.me' and not destination.startswith('http://127.0.0.1:'):
        raise ValueError('Unsupported endpoint; collector only sends to mxd.ruit.me')
    ledger.parent.mkdir(parents=True,exist_ok=True)
    connection=sqlite3.connect(ledger)
    total=0
    records={}
    # One request worker per pass; a failed request replaces it.
    session=RequestSession()
    try:
        connection.execute('CREATE TABLE IF NOT EXISTS sent (path TEXT PRIMARY KEY, status TEXT, updated REAL)')
        # Separate table so older collectors can still write the sent ledger.
        connection.execute('CREATE TABLE IF NOT EXISTS retries (path TEXT PRIMARY KEY, attempts INTEGER NOT NULL, retried REAL)')
        timeline=timeline.refresh() if timeline is not None else LocationTimeline(folder/'map_observations.jsonl')
        deferred={}
        if index is not None:
            paths = index.paths(ledger, ('sent', *FINAL_STATES))
            # Look up only this pass's candidates, not the whole ledger.
            records = {}
            names = [p.name for p in paths]
            for start in range(0, len(names), 500):
                chunk = names[start:start+500]
                records.update((row[0], (row[1], row[2])) for row in connection.execute(
                    'SELECT path,status,updated FROM sent WHERE path IN (%s)' % ','.join('?'*len(chunk)), chunk))
        else:
            paths = [folder/n for n in sorted(scan_candidates(folder))]
            records = {row[0]: (row[1], row[2]) for row in connection.execute('SELECT path,status,updated FROM sent')}
        attempts = dict(connection.execute('SELECT path,attempts FROM retries'))
        now = time.time()
        minute, hour = connection.execute('SELECT COALESCE(SUM(retried>=?),0),COALESCE(SUM(retried>=?),0) FROM retries',
                                          (now-60, now-3600)).fetchone()
        budget = max(0, min(RETRY_PER_MINUTE-minute, RETRY_PER_HOUR-hour))
        paths = [p for p in paths if not p.stem.endswith('_zh')]
        def report_queue():
            if on_event:
                on_event(dict(type='upload_queue', pending=sum(
                    records.get(p.name, ('',))[0] not in ('sent', *FINAL_STATES) for p in paths)))
        report_queue()
        # New captures first. Older v0.6.49 rejected_400 entries automatically
        # become eligible, without deleting or migrating the user's ledger.
        paths.sort(key=lambda p: p.name in records)
        headers = {'Authorization': 'Bearer '+config['token'], 'Content-Type': 'application/json'}
        batch, batch_bytes = [], [0]

        def settle(path, route, payload, tries, error=None):
            """Records one upload's outcome; raises only what stops the pass."""
            nonlocal total
            if error is None:
                state = 'sent'; total += int(path.name.startswith('shop_'))
            elif isinstance(error, urllib.error.HTTPError) and error.code in (400, 409, 413):
                state = 'rejected_'+str(error.code)
                detail = rejection(error, payload)
                if error.code == 400:
                    tries += 1
                    attempts[path.name] = tries
                    connection.execute('INSERT INTO retries VALUES (?,?,NULL) ON CONFLICT(path) DO UPDATE SET attempts=excluded.attempts',
                                       (path.name, tries))
                    # A clock-ahead capture would later land with a future
                    # timestamp, so it is never retried.
                    if detail['reason'] == 'capture_time_ahead':state = 'rejected_clock'
                    elif tries >= RETRY_ATTEMPTS:state = 'rejected_final'
                detail.update(file=path.name, route=route, final=state != 'rejected_400')
                # One bounded latest diagnostic; original captures stay intact.
                diagnostic = ledger.with_suffix('.last-error.json')
                temporary = diagnostic.with_suffix('.pending')
                temporary.write_text(json.dumps(detail), encoding='utf-8')
                os.replace(temporary, diagnostic)
                print(f'Upload rejected ({error.code}): {detail["reason"]}; file={path.name}',flush=True)
                if on_event:on_event(dict(type='upload_rejected', **detail))
            elif isinstance(error, urllib.error.HTTPError) and (error.code == 408 or 500 <= error.code < 600):
                error.upload_route = route
                deferred.setdefault(route, error)
                return
            elif (not isinstance(error, urllib.error.HTTPError)
                  and isinstance(error, (urllib.error.URLError, TimeoutError, ConnectionError))):
                error.upload_route = route
                deferred.setdefault(route, error)
                return
            else:
                # Authentication and the collector-wide 429 quota apply to
                # every route. Stop immediately and retain Retry-After.
                error.upload_route = route
                raise error
            updated = time.time()
            connection.execute('INSERT INTO sent VALUES (?,?,?) ON CONFLICT(path) DO UPDATE SET status=excluded.status,updated=excluded.updated',
                               (path.name,state,updated));connection.commit()
            records[path.name] = (state, updated)
            if total and total % 10 == 0:report_queue()

        def send_one(path, route, payload, tries):
            try:
                result=request_json(destination+route, payload, headers, stop=stop, session=session)
                if not result.get('ok'):raise ValueError('Upload was not acknowledged')
            except (urllib.error.URLError, TimeoutError, ConnectionError) as error:
                settle(path, route, payload, tries, error)
            else:
                settle(path, route, payload, tries)

        def flush():
            route = '/api/v1/observations'
            items = batch[:]; batch.clear(); batch_bytes[0] = 0
            if not items or route in deferred:return
            if len(items) == 1 or destination in _batch_unsupported:
                for item in items:
                    if route in deferred:break
                    send_one(item[0], route, *item[1:])
                return
            try:
                result = request_json(destination+route+'/batch', {'observations': [item[1] for item in items]},
                                      headers, stop=stop, session=session, timeout=BATCH_TIMEOUT)
                results = result.get('results') if result.get('ok') else None
                if not isinstance(results, list) or len(results) != len(items):
                    raise ValueError('Upload was not acknowledged')
            except urllib.error.HTTPError as error:
                if error.code in (400, 404, 405, 413):
                    # An older service has no batch route; a rejected envelope
                    # falls back to single uploads so each file gets its own result.
                    if error.code in (404, 405):_batch_unsupported.add(destination)
                    for item in items:
                        if route in deferred:break
                        send_one(item[0], route, *item[1:])
                    return
                for item in items:settle(item[0], route, item[1], item[2], error)
                return
            except (urllib.error.URLError, TimeoutError, ConnectionError) as error:
                settle(items[0][0], route, items[0][1], items[0][2], error)
                return
            date = formatdate(result.get('server_time') or time.time(), usegmt=True)
            for (path, payload, tries), outcome in zip(items, results):
                status = outcome.get('status') if isinstance(outcome, dict) else None
                if status in (200, 201):
                    settle(path, route, payload, tries)
                elif isinstance(status, int):
                    body = json.dumps({'error': outcome.get('error')}).encode()
                    settle(path, route, payload, tries, urllib.error.HTTPError(
                        destination+route, status, 'Service request rejected', {'Date': date}, io.BytesIO(body)))
                else:
                    raise ValueError('Upload was not acknowledged')

        for path in paths:
            if stop is not None and stop.is_set():break
            if path.stem.endswith('_zh'):continue
            previous = records.get(path.name)
            if previous:
                status, updated = previous
                if status != 'rejected_400':continue
                age = time.time() - updated
                if 0 <= age < 3600 or budget <= 0:continue
            try:
                data=json.loads(path.read_text(encoding='utf-8'))
                observed = data.get('observed_at', data.get('time')) if isinstance(data, dict) else None
                if previous and type(observed) in (int, float) and observed < time.time() - UPLOAD_WINDOW - 3600:
                    # Outside the server's 30-day window: it can never be accepted.
                    updated = time.time()
                    connection.execute('INSERT INTO sent VALUES (?,?,?) ON CONFLICT(path) DO UPDATE SET status=excluded.status,updated=excluded.updated',
                                       (path.name,'rejected_final',updated));connection.commit()
                    records[path.name] = ('rejected_final', updated)
                    continue
                if path.name.startswith('grind_'):
                    payload = data
                    route = '/api/v1/collector/grind-session'
                elif path.name.startswith('roster_'):
                    from market_presence import roster_payload
                    payload = roster_payload(data)
                    route = '/api/v1/collector/room-roster'
                elif path.name.startswith('presence_'):
                    from market_presence import departure_payload
                    payload = departure_payload(data)
                    route = '/api/v1/collector/player-departure'
                else:
                    if data.get('owner') is None:
                        from market_shop_owner import owner_from_snapshot
                        owner=owner_from_snapshot(data,folder)
                        if owner is not None: data['owner']=owner
                    location=timeline.resolve(data['session'],data['time'],data.get('market_location'))
                    payload=from_snapshot(data,location)
                    context=timeline.resolve_context(data['session'],data['time'])
                    if context: payload['map_context']={k:context[k] for k in ('channel','map_id')}
                    route = '/api/v1/observations'
            except (ValueError,KeyError,TypeError,OSError):
                # A file could still be being written; retry next pass.
                continue
            if route in deferred:continue
            # Legacy rejected_400 rows have no count; they failed at least once.
            tries = attempts.get(path.name, 1 if previous else 0)
            if previous:
                budget -= 1
                # Count the retry before sending, so a 429 or timeout still spends budget.
                connection.execute('INSERT INTO retries VALUES (?,?,?) ON CONFLICT(path) DO UPDATE SET retried=excluded.retried',
                                   (path.name, tries, time.time()));connection.commit()
            if route == '/api/v1/observations' and destination not in _batch_unsupported:
                batch.append((path, payload, tries))
                batch_bytes[0] += len(json.dumps(payload, ensure_ascii=False).encode())
                if len(batch) >= BATCH_SIZE or batch_bytes[0] >= BATCH_BYTES:
                    flush()
                continue
            send_one(path, route, payload, tries)
        if not (stop is not None and stop.is_set()):
            flush()
        report_queue()
        if deferred:raise next(iter(deferred.values()))
        return total
    except Exception as error:
        error.uploaded_count = total
        raise
    finally:
        if index is not None:
            # Uploaded and final files never need another look.
            index.forget([name for name, (status, _) in records.items() if status in ('sent', *FINAL_STATES)])
        session.close()
        connection.close()


def profile(path):
    path.write_text('''<?xml version="1.0" encoding="UTF-8"?>
<ProxifierProfile version="102" platform="Windows" product_id="0" product_minver="400">
<Options><Resolve><AutoModeDetection enabled="true"/><ViaProxy enabled="false"/></Resolve><HandleDirectConnections enabled="false"/></Options>
<ProxyList><Proxy id="100" type="SOCKS5"><Address>127.0.0.1</Address><Port>1088</Port><Options>0</Options></Proxy></ProxyList>
<ChainList/><RuleList>
<Rule enabled="true"><Name>Localhost</Name><Targets>localhost; 127.0.0.1; ::1</Targets><Action type="Direct"/></Rule>
<Rule enabled="true"><Name>ClassicWorld Market</Name><Applications>MapleStory.exe</Applications><Ports>8500-8599</Ports><Action type="Proxy">100</Action></Rule>
<Rule enabled="true"><Name>Default</Name><Action type="Direct"/></Rule>
</RuleList></ProxifierProfile>''',encoding='utf-8')


def start_dashboard(home, config_path, folder, port=8780, open_browser=True):
    import uuid
    import psutil
    instance=uuid.uuid4().hex
    home=Path(home);home.mkdir(parents=True,exist_ok=True)
    command=[sys.executable]
    if not getattr(sys,'frozen',False):command.append(str(Path(__file__).resolve()))
    command.extend(['--dashboard-only','--home',str(home),'--config',str(config_path),
                    '--folder',str(folder),'--dashboard-port',str(port),'--dashboard-instance',instance,
                    '--dashboard-parent-pid',str(os.getpid()),'--dashboard-parent-created',str(psutil.Process().create_time()),'--no-browser'])
    with (home/'dashboard.log').open('a',encoding='utf-8') as log:
        process=subprocess.Popen(command,stdin=subprocess.DEVNULL,stdout=log,stderr=subprocess.STDOUT,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0)
    deadline=time.monotonic()+10
    while time.monotonic()<deadline and process.poll() is None:
        try:
            ready=json.loads((home/'dashboard.json').read_text(encoding='utf-8'))
            if ready.get('instance')==instance:
                print('Personal alerts: '+ready['url'],flush=True)
                if open_browser:
                    import webbrowser
                    webbrowser.open(ready['url'])
                return process
        except (OSError,ValueError,KeyError):pass
        time.sleep(.05)
    stop_dashboard(process)
    raise RuntimeError('Personal dashboard did not start; see dashboard.log')


def stop_dashboard(process):
    if process is None or process.poll() is not None:return
    if os.name=='nt':
        # The Windows venv launcher can have a different PID from Python itself.
        # Stop only this spawned dashboard's process tree, never the collector/game.
        # CREATE_NO_WINDOW: a console tool started by the windowed app would flash a black window.
        subprocess.run(['taskkill','/PID',str(process.pid),'/T','/F'],capture_output=True,
            creationflags=subprocess.CREATE_NO_WINDOW)
    else:process.terminate()
    try:process.wait(timeout=5)
    except subprocess.TimeoutExpired:process.kill();process.wait(timeout=5)


def main(argv=None, stop_event=None, update_argv=None, on_event=None, prepare_update=None, feed=None):
    from capture_feed import BACKENDS, NATIVE_ONLY
    default=Path(os.environ.get('LOCALAPPDATA',str(Path.home())))/'ClassicWorldMarket'
    parser=argparse.ArgumentParser()
    parser.add_argument('--home',type=Path,default=default)
    parser.add_argument('--version',action='version',version='ClassicWorldCollector '+VERSION)
    parser.add_argument('--check-updates',action='store_true',help='Check official stable releases without capture')
    parser.add_argument('--repair-history',action='store_true',help='Restore missing historical locations from saved captures, without starting capture')
    parser.add_argument('--no-update',action='store_true',help='Disable automatic update checks for this run')
    parser.add_argument('--apply-update',type=Path,help=argparse.SUPPRESS)
    parser.add_argument('--legacy-update-bridge',type=Path,help=argparse.SUPPRESS)
    parser.add_argument('--check-firewall',action='store_true',help='Configure and verify only this executable game-port firewall rule; no capture or upload')
    parser.add_argument('--backend',choices=BACKENDS,default=BACKENDS[0],help='windows: native + WinDivert, native: IPv4 only, windivert: legacy driver only')
    parser.add_argument('--config',type=Path)
    parser.add_argument('--folder',type=Path)
    parser.add_argument('--upload-only',action='store_true',help='Use an already-running collector')
    parser.add_argument('--proxy',action='store_true',help='Legacy SOCKS mode; requires Proxifier')
    parser.add_argument('--capture-only',action='store_true',help='Local passive diagnostics, no upload')
    parser.add_argument('--seconds',type=int,default=0,help='Limit passive diagnostics duration')
    parser.add_argument('--once',action='store_true')
    parser.add_argument('--setup',action='store_true')
    parser.add_argument('--self-test',action='store_true',help='Check bundled codec without game or credentials')
    parser.add_argument('--dashboard-only',action='store_true',help='Open personal alerts without loading the capture driver')
    parser.add_argument('--dashboard-port',type=int,default=8780)
    parser.add_argument('--dashboard-instance',default='',help=argparse.SUPPRESS)
    parser.add_argument('--dashboard-parent-pid',type=int,default=0,help=argparse.SUPPRESS)
    parser.add_argument('--dashboard-parent-created',type=float,default=0,help=argparse.SUPPRESS)
    parser.add_argument('--no-dashboard',action='store_true')
    parser.add_argument('--no-browser',action='store_true')
    args=parser.parse_args(argv);args.home.mkdir(parents=True,exist_ok=True)
    if args.legacy_update_bridge:
        from collector_legacy_update import run_bridge
        run_bridge(args.legacy_update_bridge);return
    if args.apply_update:
        from collector_update import apply_plan
        apply_plan(args.apply_update);return
    if args.check_updates:
        from collector_update import read_release
        update=read_release()
        print(json.dumps(dict(current=VERSION,available=update['version'] if update else None)));return
    if args.dashboard_only:
        from collector_dashboard import run
        config=json.loads((args.config or args.home/'member.json').read_text(encoding='utf-8'))
        run(args.home,config,args.folder or args.home/'captures',args.dashboard_port,args.dashboard_instance,args.dashboard_parent_pid,args.dashboard_parent_created)
        return
    if args.repair_history:
        from collector_history import repair_history
        config=json.loads((args.config or args.home/'member.json').read_text(encoding='utf-8-sig'))
        recovered=repair_history([args.folder or args.home/'captures',*config.get('extra_folders',[])],config,upload_opener,threading.Event())
        print(f'Restored locations for {recovered} historical observations.',flush=True)
        return
    if args.self_test:
        from market_proxy import Proxy, allowed_destination
        from classicworld_codec import aes_payload, advance
        iv=bytes.fromhex('01020304');plain=b'codec-self-test'
        assert aes_payload(aes_payload(plain,iv),iv)==plain
        assert len(advance(iv))==4
        from game_transport import Stream, cw_transport
        if getattr(sys, 'frozen', False) and cw_transport is None:
            raise RuntimeError('Missing Rust transport')
        if cw_transport is not None:
            from probe_session_crypto import shuffle
            from classicworld_codec import AES_KEY, frame_header
            incoming = frame_header(len(plain), iv) + aes_payload(plain, iv)
            assert cw_transport.read_frame(incoming, iv, shuffle, AES_KEY) == (plain, advance(iv))
            assert cw_transport.shop_candidates(bytes(8)) == []
            assert cw_transport.stat_values(bytes(11), {}) is None
            if sys.platform == 'win32':
                assert hasattr(cw_transport, 'Receiver')
            stream = Stream(0xffffffff)
            assert stream.feed(0, b'b', 0) == b''
            assert stream.feed(0xffffffff, b'a', 1) == b'ab'
            assert cw_transport.decode_server(b'bc', iv, shuffle) == (b'ab', advance(iv))
            assert cw_transport.frame_record(b'{"t":1,"s":"test","h":"00"}')['h'] == '00'
        print('Codec self-test passed', 'backend=' + BACKENDS[0], flush=True)
        from collector_legacy_update import maybe_start_bridge
        maybe_start_bridge();return
    if args.check_firewall or not (args.once or args.upload_only or args.proxy):
        import ctypes
        if os.name=='nt' and not ctypes.windll.shell32.IsUserAnAdmin():
            if getattr(sys,'frozen',False):
                result=ctypes.windll.shell32.ShellExecuteW(None,'runas',sys.executable,
                    subprocess.list2cmdline(sys.argv[1:]),None,1)
                if result<=32:raise PermissionError('Administrator permission was declined')
                return
            raise PermissionError('Run Python as administrator for passive capture')
    if args.check_firewall:
        from native_firewall import ensure_capture_firewall
        print(json.dumps(dict(event='firewall_ready',**ensure_capture_firewall())),flush=True)
        return
    if args.capture_only:
        from market_passive import run
        run(args.folder or args.home/'captures',args.seconds,args.backend);return
    config_path=args.config or args.home/'member.json'
    new_identity=not config_path.exists()
    config=ensure_identity(config_path)
    print('Collector ID: '+config.get('member_id','existing'),flush=True)
    if args.proxy and (args.setup or new_identity or not (args.home/'ClassicWorldMarket.ppx').exists()):
        profile(args.home/'ClassicWorldMarket.ppx')
        print('Saved private local settings. Import ClassicWorldMarket.ppx in Proxifier. Proxifier is separate software and may require a license.')
        if args.setup:return
    folder=args.folder or args.home/'captures';folder.mkdir(parents=True,exist_ok=True)
    ledger=args.home/'upload.sqlite'
    capture_changed=threading.Event()
    stopping=stop_event if stop_event is not None else threading.Event()
    update_ready=[]
    def history_worker():
        from collector_history import repair_history
        for attempt in range(3):
            if stopping.is_set():return
            try:
                recovered=repair_history([folder,*config.get('extra_folders',[])],config,upload_opener,stopping)
                if recovered:print(f'Restored locations for {recovered} historical observations.',flush=True)
                return
            except Exception as error:
                print(f'Historical location recovery deferred ({type(error).__name__}).',flush=True)
                if stopping.wait(60*(attempt+1)):return
    # Kept across passes and upload-thread restarts; see collector_capture_index.
    indexes={os.path.normcase(str(Path(p).resolve())):CaptureIndex(Path(p).resolve(), wake=None if args.once else capture_changed.set)
             for p in [folder,*config.get('extra_folders',[])]}
    timelines={}
    def tracked(source):
        key=os.path.normcase(str(Path(source).resolve()))
        if key not in timelines:timelines[key]=FollowingTimeline(Path(key)/'map_observations.jsonl')
        return dict(index=indexes[key],timeline=timelines[key])
    def worker():
        attempts = 0
        while not stopping.is_set():
            capture_changed.clear()
            retry=False
            count=0
            try:
                count=upload_once(folder,config,ledger,stop=stopping,on_event=on_event,**tracked(folder))
                for extra in config.get('extra_folders',[]):
                    import hashlib
                    source=Path(extra)
                    extra_ledger=args.home/('upload_'+hashlib.sha256(str(source.resolve()).encode()).hexdigest()[:12]+'.sqlite')
                    count+=upload_once(source,config,extra_ledger,stop=stopping,**tracked(source))
                attempts=0
            except Exception as error:
                count+=getattr(error,'uploaded_count',0)
                if args.once:
                    raise
                retry=True
                attempts+=1
                detail=upload_failure_event(error)
                print('Upload deferred: '+json.dumps(detail,ensure_ascii=True),flush=True)
                # Auth failures require intervention. Transient HTTP failures
                # retain the queue and respect Retry-After, even if new captures
                # arrive continuously and keep the filesystem event signalled.
                delay = 300 if isinstance(error, urllib.error.HTTPError) and error.code in (401,403) else retry_delay(attempts,error)
            finally:
                if count:
                    print(f'Uploaded {count} observations.',flush=True)
                    if on_event:on_event({'type':'uploaded','count':count})
                if retry and on_event:on_event(detail)
            if args.once or stopping.is_set():break
            if retry:stopping.wait(delay)
            # New files wake the uploader at once; idle passes only serve
            # hourly retries of earlier rejections.
            else:capture_changed.wait(IDLE_PASS_SECONDS)
    def owner_history_worker():
        from collector_owner_migration import migrate_owners
        import hashlib
        sources=[(folder,ledger)]
        for extra in config.get('extra_folders',[]):
            source=Path(extra)
            sources.append((source,args.home/('upload_'+hashlib.sha256(str(source.resolve()).encode()).hexdigest()[:12]+'.sqlite')))
        # Historical repairs never block the event-driven live uploader. Share
        # one rate budget across capture folders and retry interrupted batches.
        while not stopping.is_set():
            for source,source_ledger in sources:
                if stopping.is_set():return
                try:
                    count=migrate_owners(source,config,source_ledger,upload_opener(),stop=stopping,limit=10)
                    if count:print(f'Restored shop owners for {count} historical observations.',flush=True)
                except (OSError,ValueError,sqlite3.Error):
                    pass
                if stopping.wait(10):return
    if args.once:worker();return
    from watchdog.observers import Observer
    from watchdog.events import FileSystemEventHandler
    class CaptureHandler(FileSystemEventHandler):
        def on_any_event(self,event):
            path=getattr(event,'dest_path','') or event.src_path
            if event.is_directory:return
            directory,name=os.path.split(path)
            if upload_candidate(name):
                index=indexes.get(os.path.normcase(directory))
                if index is not None:index.note(name)
                capture_changed.set()
            elif name=='map_observations.jsonl':
                capture_changed.set()
    observer=Observer()
    sources={folder.resolve(),*(Path(p).resolve() for p in config.get('extra_folders',[]))}
    for source in sources:
        source.mkdir(parents=True,exist_ok=True)
        observer.schedule(CaptureHandler(),str(source),recursive=False)
    observer.start()
    dashboard=None
    if not args.no_dashboard:
        try:dashboard=start_dashboard(args.home,config_path,folder,args.dashboard_port,not args.no_browser)
        except Exception as error:print(f'Personal alerts unavailable ({type(error).__name__}); see dashboard.log.',flush=True)
    if getattr(sys,'frozen',False) and os.name=='nt' and not args.no_update and not args.proxy and not NATIVE_ONLY:
        from collector_update import start_checker
        update_options = {'prepare_restart': prepare_update} if prepare_update else {}
        start_checker(args.home,stopping,update_ready,sys.argv[1:] if update_argv is None else update_argv,capture_changed,endpoint=config['endpoint'],
            # Only a process that captures has game connections to keep across the update.
            handoff=None if args.upload_only else folder,**update_options)
    upload_thread=None
    history_thread=None
    owner_thread=None
    try:
        history_thread=threading.Thread(target=history_worker,daemon=True);history_thread.start()
        owner_thread=threading.Thread(target=owner_history_worker,daemon=True);owner_thread.start()
        if args.upload_only:worker();return
        def supervise_upload():
            while not stopping.is_set():
                try:
                    worker()
                except Exception as error:
                    print(f'Upload worker failed ({type(error).__name__}), retaining queue.', flush=True)
                if stopping.wait(1):
                    return
        upload_thread = threading.Thread(target=supervise_upload, daemon=True, name='market-upload')
        upload_thread.start()
        if not args.proxy:
            from market_passive import run
            print('Receive-only capture: ' + args.backend + ' backend. Restoring available connections.',flush=True)
            run(folder,args.seconds,args.backend,stop_event=stopping,on_event=on_event,config=config,feed=feed);return
        from market_proxy import Proxy
        print('Local proxy 127.0.0.1:1088. Reconnect game channel after importing profile. Browse manually. Close game session before stopping collector.',flush=True)
        asyncio.run(Proxy(folder,allow_requests=False,market_only=True).run())
    finally:
        stopping.set();capture_changed.set()
        observer.stop();observer.join(timeout=5)
        stop_dashboard(dashboard)
        if upload_thread:upload_thread.join(timeout=40)
        if history_thread:history_thread.join(timeout=25)
        if owner_thread:owner_thread.join(timeout=20)
        if update_ready and (upload_thread is None or not upload_thread.is_alive()):
            path,bundle=update_ready[0]
            from collector_update import HELPERS,start_helper,helper_log
            if str(path) not in HELPERS:
                # Capture has already stopped: the connections cannot be handed over.
                helper_log(args.home,'helper_started_late')
                start_helper(path,bundle)


if __name__=='__main__':
    try:main()
    except KeyboardInterrupt:pass
    except Exception as error:
        if '--once' in sys.argv:
            import traceback
            traceback.print_exc()
        print(f'Collector stopped: {type(error).__name__}: {error}',flush=True)
        if getattr(sys,'frozen',False) and '--apply-update' not in sys.argv and sys.stdin and sys.stdin.isatty():
            try:input('Press Enter to exit.')
            except EOFError:pass
        sys.exit(1)
