"""Build the unified release from a pinned scanner checkout and collector sources."""
import argparse
import ast
import json
import os
import hashlib
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path


def modules(root, initial):
    found, pending = set(), list(initial)
    while pending:
        name = pending.pop()
        path = root / (name.replace('.', '/') + '.py')
        if name in found or not path.is_file():
            continue
        found.add(name)
        for node in ast.walk(ast.parse(path.read_text(encoding='utf-8-sig'))):
            if isinstance(node, ast.Import): pending.extend(a.name for a in node.names)
            if isinstance(node, ast.ImportFrom) and node.module: pending.append(node.module)
    return found


def stage_web(root, destination):
    # Vite lists CSS and other assets on their importing entries, not as
    # separate manifest rows. Keep the whole current build, not just JS files.
    web = root / 'web'
    vite = json.loads((web / 'react/.vite/manifest.json').read_text(encoding='utf-8'))
    files = {row['file'] for row in vite.values()}
    files.update(name for row in vite.values() for field in ('css', 'assets') for name in row.get(field, []))
    for name in files:
        path = (web / 'react' / name).resolve()
        if not path.is_relative_to((web / 'react').resolve()) or not path.is_file():
            raise ValueError('Missing or invalid frontend build asset: ' + name)
    chunks = {Path(name).name for name in files if name.startswith('chunks/')}
    def ignore_web(folder, names):
        ignored = set(shutil.ignore_patterns('images', 'releases', 'tests', '*.map')(folder, names))
        # The overlay already ships desktop_ui/voice. Only the hosted
        # screen reader needs a second URL for the same clips.
        if Path(folder) == web / 'grind':
            ignored.add('voice')
        if Path(folder) == web / 'react/chunks':
            ignored.update(name for name in names if name not in chunks)
        return ignored
    shutil.copytree(web, destination, ignore=ignore_web)


def stage(root, scanner, destination):
    core = modules(root, ['unified_client', 'shared_client', 'market_movement'])
    scan = modules(scanner, ['full_market_scan', 'channel_state_collector',
                            'position_state_collector', 'cloud_scan', 'control_state'])
    # Standalone collector tests and scanner both need the snapshot parser.
    # Ship one copy and fail closed if the pinned scanner ever diverges.
    if 'character_snapshot' in core & scan:
        if (root / 'character_snapshot.py').read_text(encoding='utf-8-sig') != (scanner / 'character_snapshot.py').read_text(encoding='utf-8-sig'):
            raise ValueError('Conflicting character_snapshot parsers')
        scan.remove('character_snapshot')
    # Never accidentally bundle the scanner repository's older collector files.
    if core & scan:
        raise ValueError('Conflicting runtime modules: ' + str(core & scan))
    for base, names in [(root, core), (scanner, scan)]:
        for name in names:
            relative = Path(name.replace('.', '/') + '.py')
            target = destination / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(base / relative, target)
    for name in ('maple_crypto_constants.cs', 'market_index.html', 'market_ui.js',
                 'market_ui.css', 'market_i18n.js', 'market_watchlist.js'):
        shutil.copy2(root / name, destination / name)
    # A desktop update installs fresh web entry points. Historical website
    # chunks are only needed by old browser pages, not by this new install.
    stage_web(root, destination / 'web')
    shutil.copytree(scanner / 'tools/market_bot_templates', destination / 'tools/market_bot_templates')
    shutil.copytree(root / 'desktop_ui', destination / 'desktop_ui')
    shutil.copytree(root / 'assets/sweep', destination / 'assets/sweep')
    for name in ('font.json', 'catalog.json'):
        shutil.copy2(root / 'server/crates/market-core/assets' / name,
                     destination / 'assets/sweep' / ('shop-font.json' if name == 'font.json' else name))
    shutil.copy2(root / 'assets/app-icon.ico', destination / 'app-icon.ico')
    return core, scan


def build_transport(root, source, output):
    crate = root / 'client-rust'
    compiler = subprocess.check_output(['rustc', '-vV'], text=True)
    target = next(line.split(': ', 1)[1] for line in compiler.splitlines() if line.startswith('host: '))
    if target not in ('x86_64-pc-windows-msvc', 'x86_64-pc-windows-gnu'):
        raise ValueError('Use a native Windows x64 Rust toolchain')
    env = dict(os.environ, PYO3_PYTHON=sys.executable)
    subprocess.run(['cargo', 'build', '--locked', '--release', '--target', target,
                    '--target-dir', str(crate / 'target')], cwd=crate, env=env, check=True)
    shutil.copy2(crate / 'target' / target / 'release/cw_transport.dll', source / 'cw_transport.pyd')
    shutil.copy2(crate / 'target' / target / 'release/classicworld-transport.exe', output / 'ClassicWorldProbe.exe')
    metadata = json.loads(subprocess.check_output(
        ['cargo', 'metadata', '--locked', '--format-version', '1', '--filter-platform', target],
        cwd=crate, env=env))
    notices = []
    for package in sorted(metadata['packages'], key=lambda p: (p['name'], p['version'])):
        if package['source'] is None:
            continue
        folder = Path(package['manifest_path']).parent
        files = sorted(p for p in folder.glob('LICENSE*') if p.is_file())
        if not files:
            raise ValueError('Missing Rust license for ' + package['name'])
        notices.append(f"{package['name']} {package['version']} ({package['license']})")
        for license_path in files:
            notices.extend([license_path.name, license_path.read_text(encoding='utf-8')])
    (output / 'COPYING.Rust').write_text('\n'.join(notices), encoding='utf-8')


def python_notices(bundle):
    """Follow only declared dependencies. Never copy an environment or RECORD files."""
    from importlib.metadata import distribution
    from packaging.requirements import Requirement
    from packaging.utils import canonicalize_name

    python_license = Path(sys.base_prefix) / 'LICENSE.txt'
    notices = ['Python ' + sys.version.split()[0], python_license.read_text(encoding='utf-8')]
    roots = ['cryptography', 'watchdog', 'Flask', 'waitress', 'pyinstaller', 'truststore',
             'psutil', 'opencv-python-headless', 'PyAutoGUI', 'Pillow', 'numpy', 'mss', 'pywebview']
    seen = set()
    while roots:
        name = canonicalize_name(roots.pop())
        if name in seen:
            continue
        seen.add(name)
        package = distribution(name)
        for raw in package.requires or ():
            dep = Requirement(raw)
            if not dep.marker or dep.marker.evaluate():
                roots.append(dep.name)
        notices.append(f'\n===== {name} {package.version} =====')
        licenses = [p for p in package.files or () if p.parts[0].endswith('.dist-info')
                    and '..' not in p.parts and p.name.upper().startswith(('LICENSE', 'LICENCE', 'COPYING', 'NOTICE'))]
        if not licenses:
            label = package.metadata.get('License-Expression') or package.metadata.get('License') or 'unknown'
            notices.append('No license file in distribution metadata. Declared license: ' + label)
        for path in sorted(licenses):
            notices.extend([str(path), package.locate_file(path).read_text(encoding='utf-8', errors='replace')])
    (bundle/'COPYING.Python').write_text('\n'.join(notices), encoding='utf-8')


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--scanner',type=Path,default=Path(__file__).parent/'scanner')
    parser.add_argument('--native-preview', action='store_true', help='Isolated dual-stack preview without driver or automatic upgrades')
    parser.add_argument('--windivert',type=Path)
    parser.add_argument('--windivert-source',type=Path)
    args=parser.parse_args()
    root=Path(__file__).resolve().parent
    commit=subprocess.check_output(['git','-C',str(root),'rev-parse','HEAD'],text=True).strip()
    for ref in ('main','gitlab/main'):
        if subprocess.check_output(['git','-C',str(root),'rev-parse',ref],text=True).strip()!=commit:
            raise ValueError('Release must be built from the pushed main commit')
    if subprocess.check_output(['git','-C',str(root),'status','--porcelain','--untracked-files=no'],text=True).strip():
        raise ValueError('Release sources must be clean')
    scanner_commit=subprocess.check_output(['git','-C',str(args.scanner),'rev-parse','HEAD'],text=True).strip()
    pinned=subprocess.check_output(['git','-C',str(root),'rev-parse',commit+':scanner'],text=True).strip()
    if scanner_commit!=pinned or subprocess.check_output(['git','-C',str(args.scanner),'status','--porcelain'],text=True).strip():
        raise ValueError('Scanner must match the clean pinned submodule')
    # Fail here rather than ship a successful freeze with missing optional
    # imports that only fail when an updater starts the scanner self-test.
    import cv2, numpy, mss, pyautogui, webview, clr
    from collector_update import VERSION
    flavor = 'native-preview' if args.native_preview else 'unified'
    output=root/'dist'/(flavor+'-'+time.strftime('%Y%m%d_%H%M%S'))
    source=output/'source';source.mkdir(parents=True)
    stage(root,args.scanner.resolve(),source)
    build_transport(root, source, output)
    if not args.native_preview:
        if not args.windivert or not args.windivert_source:
            parser.error('The full build requires WinDivert binaries and source')
        driver = args.windivert.resolve()
        for name in ('WinDivert.dll','WinDivert64.sys'):
            if not (driver/name).is_file(): raise ValueError('Missing driver: '+name)
        if not (driver.parent/'LICENSE').is_file() or not args.windivert_source.is_file():
            raise ValueError('WinDivert license and corresponding source are required')
    command=[sys.executable,'-m','PyInstaller','--noconfirm','--clean','--onedir','--windowed',
        '--icon',str(source/'app-icon.ico'),
        '--name','ClassicWorldCollector','--distpath',str(output),'--workpath',str(output/'build'),
        '--specpath',str(output),'--paths',str(source),'--collect-all','cryptography',
        '--collect-submodules','mss','--hidden-import','psutil','--collect-all','webview',
        '--hidden-import','webview.platforms.edgechromium','--hidden-import','clr',
        '--exclude-module','PIL.AvifImagePlugin','--exclude-module','tkinter',
        '--exclude-module','PyQt5','--exclude-module','PyQt6','--exclude-module','PySide6']
    import ssl
    policy=Path(ssl.__file__).with_name('codex-rejected-cas.pem')
    if policy.is_file():
        command += ['--add-data',f'{policy};.']
    for name in ('maple_crypto_constants.cs','market_index.html','market_ui.js','market_ui.css','market_i18n.js','market_watchlist.js','app-icon.ico'):
        command += ['--add-data',f'{source/name};.']
    for name in ('web','tools/market_bot_templates','desktop_ui','assets/sweep'):
        command += ['--add-data',f'{source/name};{name}']
    if args.native_preview:
        (source/'native-only').write_text('dual-stack', encoding='ascii')
        command += ['--add-data',f'{source/"native-only"};.']
    else:
        command += ['--add-binary',f'{driver/"WinDivert.dll"};vendor/windivert/WinDivert-2.2.2-A/x64',
                    '--add-data',f'{driver/"WinDivert64.sys"};vendor/windivert/WinDivert-2.2.2-A/x64']
    command += ['--hidden-import', 'cw_transport', str(source/'unified_client.py')]
    subprocess.run(command,cwd=source,check=True)
    bundle=output/'ClassicWorldCollector'
    if args.native_preview and any(p.suffix.lower() == '.sys' or 'windivert' in p.name.lower() for p in bundle.rglob('*')):
        raise ValueError('Driver in native preview')
    # Exercise the actual windowed executable, including its stdout pipes.
    for flag, marker in [('--version', VERSION), ('--self-test', 'Codec self-test passed backend=' + ('native' if args.native_preview else 'windows')),
                         ('--scanner-self-test', 'Scanner self-test passed')]:
        result=subprocess.run([str(bundle/'ClassicWorldCollector.exe'),flag],capture_output=True,
            timeout=30,creationflags=subprocess.CREATE_NO_WINDOW if sys.platform=='win32' else 0)
        if result.returncode or marker.encode() not in result.stdout:
            raise RuntimeError(f'Packaged {flag} failed: {result.stderr.decode("utf-8", errors="replace")}')
    # The scanner uses images only, never OpenCV's video decoder. Keep the
    # archive below older collectors' 80 MiB automatic-update limit.
    for library in (bundle/'_internal/cv2').glob('opencv_videoio_ffmpeg*.dll'):
        library.unlink()
    for name in ('CLIENT_TRANSPORT.md','SHARED_CLIENT_GUIDE.md','COLLECTOR_QUICK_START.txt','COPYING.MapleLib','THIRD_PARTY_NOTICES.md'):
        shutil.copy2(root/name,bundle/name)
    shutil.copy2(root/'msnet_reference/LICENSE',bundle/'COPYING.msnet')
    shutil.copy2(output/'COPYING.Rust',bundle/'COPYING.Rust')
    shutil.copy2(output/'ClassicWorldProbe.exe',bundle/'ClassicWorldProbe.exe')
    shutil.copy2(args.scanner/'THIRD_PARTY_NOTICES.md',bundle/'SCANNER_NOTICES.md')
    python_notices(bundle)
    if not args.native_preview:
        shutil.copy2(driver.parent/'LICENSE',bundle/'COPYING.WinDivert')
        shutil.copy2(args.windivert_source,bundle/'WinDivert-2.2.2-source.zip')
    (bundle/'install-manifest.json').write_text(json.dumps(dict(version=VERSION,scanner_commit=scanner_commit,
        source_commit=commit,source_branch='main',capture=flavor,
        sha256={str(p.relative_to(bundle)).replace('\\','/'):hashlib.sha256(p.read_bytes()).hexdigest()
                for p in bundle.rglob('*') if p.is_file()},
        files=[str(p.relative_to(bundle)).replace('\\','/') for p in bundle.rglob('*') if p.is_file()]+['install-manifest.json']),indent=2),encoding='utf-8')
    suffix = '-native-preview' if args.native_preview else ''
    archive=root/'dist'/f'ClassicWorldCollector-windows-x64-v{VERSION}{suffix}.zip'
    with zipfile.ZipFile(archive,'w',zipfile.ZIP_DEFLATED,compresslevel=6) as z:
        for path in bundle.rglob('*'):
            if path.is_file(): z.write(path,path.relative_to(output))
    if archive.stat().st_size >= 80 * 1024**2:
        raise ValueError('Archive too large for legacy automatic updates')
    with zipfile.ZipFile(archive) as z:
        if sum(entry.file_size for entry in z.infolist()) >= 300 * 1024**2 or len(z.infolist()) > 5000:
            raise ValueError('Expanded archive too large for automatic updates')
    if not args.native_preview:
        (root/'dist/bundle-path.txt').write_text(str(bundle),encoding='utf-8')
    print('Bundle:',bundle,'Archive:',archive,flush=True)


if __name__=='__main__': main()
