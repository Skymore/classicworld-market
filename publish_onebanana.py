"""Publish two Windows layouts of one verified OneBanana build on the stable channel."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import urllib.request
import zipfile

import collector_update as legacy
from upload_collector_release import upload_files


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, data):
    if path.is_file():
        if path.read_bytes() != data:
            raise ValueError(f"Immutable file changed: {path.name}")
        return
    with path.open("xb") as f:
        f.write(data)


def package(native, head, scanner):
    m = re.fullmatch(r"OneBanana-windows-x64-(v\d{1,6}\.\d{1,6}\.\d{1,6})\.zip", native.name)
    if not m or not 0 < native.stat().st_size < 80 << 20:
        raise ValueError("Invalid native package")
    tag = m[1]
    names = ("OneBanana.exe", "COPYING.Rust", "README.md",
             "THIRD_PARTY_NOTICES.md", "COPYING.msnet", "COPYING.MapleLib", "version.txt")
    with zipfile.ZipFile(native) as z:
        expected = [f"OneBanana-{tag}/{n}" for n in names]
        if (sorted(z.namelist()) != sorted(expected)
                or sum(i.file_size for i in z.infolist()) >= 300 << 20
                or any(i.external_attr >> 28 == 10 for i in z.infolist())):
            raise ValueError("Unexpected archive layout")
        files = {n: z.read(k) for n, k in zip(names, expected)}
    if (files["version.txt"].decode().strip() != tag or head.encode() not in files["COPYING.Rust"]
            or not all(files.values()) or tag.encode() not in files["README.md"]):
        raise ValueError("Incorrect version or source")
    files[legacy.EXE] = files.pop("OneBanana.exe")
    files["_internal/version.txt"] = files.pop("version.txt")
    files["install-manifest.json"] = json.dumps(dict(
        version=tag[1:], source_commit=head, scanner_commit=scanner, source_branch="main",
        sha256={n: sha(data) for n, data in files.items()},
        files=[*files, "install-manifest.json"]), indent=2).encode()
    archive = native.with_name(f"ClassicWorldCollector-windows-x64-{tag}.zip")
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        path = tmp / archive.name
        with zipfile.ZipFile(path, "x") as z:
            for name, data in files.items():
                z.writestr(zipfile.ZipInfo("ClassicWorldCollector/" + name), data, zipfile.ZIP_DEFLATED)
        if path.stat().st_size >= 80 << 20:
            raise ValueError("Legacy update too large")
        bundle = legacy.unpack(path, tmp/"check")
        if subprocess.check_output([bundle/legacy.EXE, "--build-channel"], timeout=15).strip() != b"public":
            raise ValueError("Internal builds cannot be published")
        legacy.check_bundle(bundle, tag)
        save(archive, path.read_bytes())
    return tag, archive, files["README.md"]


def publish(native, root, source, activate):
    here = Path(__file__).resolve().parent
    def git(*args):
        return subprocess.check_output(["git", "-C", here, *args], text=True).strip()
    head = git("rev-parse", "HEAD")
    if (git("status", "--porcelain") or any(git("rev-parse", ref) != head for ref in ("main", "gitlab/main"))
            or git("ls-remote", "gitlab", "refs/heads/main").split()[0] != head):
        raise ValueError("Build from the synchronized, clean main commit")
    tag, classic, guide = package(native, head, git("rev-parse", "HEAD:scanner"))
    stable = root/"web/releases/stable.json"
    prior = stable.read_bytes()
    previous = json.loads(prior)
    if legacy.version(previous["version"]) >= legacy.version(tag):
        raise ValueError("Refusing to replace or downgrade stable")
    if source.name != f"OneBanana-{tag}-source.zip":
        raise ValueError("Missing reviewed source")
    with zipfile.ZipFile(source) as z:
        if (z.read("SOURCE_COMMIT.txt").decode().strip() != head or
                any(re.search(r"(?i)(^/|:|\\|\.\./|shared_data/|market_data/|web/releases/|member\.json|owner\.json|\.env|\.(pcap\w*|etl|jsonl|gz|exe|dll|sys|log|db|sqlite|key|pem|zip)$)", n)
                    for n in z.namelist())):
            raise ValueError("Source archive review failed")
    base = legacy.DOWNLOAD_BASES[1] + tag + "/"
    def asset(p):
        return dict(url=base+p.name, size=p.stat().st_size, sha256=sha(p.read_bytes()))
    manifest = dict(schema=1, channel="stable", version=tag, source_commit=head,
                    windows_x64=asset(classic), rust_windows_x64=asset(native), source=asset(source))
    legacy.release_info(manifest, current="0.0.0")
    folder = stable.parent/tag
    folder.mkdir(exist_ok=True)
    files = [classic, native, source]
    for path in files:
        save(folder/path.name, path.read_bytes())
    notes = (f"OneBanana {tag} Windows x64\n\n"
             "采集期间可检查并下载更新，确认后等待任务结束再安装。动态栏不再显示收包计数，正式版移除调试菜单与探针。\n"
             "修复登录完成后仍显示浏览器提示的问题。账号页自动刷新设备状态，离线设备不再显示可以扫货。\n"
             "Rust 正式版，沿用原界面，使用 Windows 原生采集，无需安装 WinDivert。需 WebView2。\n"
             "官网下载兼容包运行 ClassicWorldCollector.exe，独立包运行 OneBanana.exe。\n"
             "从旧版升级时暂停采集。请以管理员身份运行，选择手动逛摊后重新连接游戏。"
             "需要时重新登录和导入设置。上传需确认。旧版数据保留。\n"
             "修正相邻场次边界与重连金币，优化历史重算。旧记录有缺口时可能无法还原。\n"
             "IPv6 本机回环被动收包仍有限制，支持自定义入口的代理可在刷图设置中选择代理转接。"
             "未验证所有商业加速器。安装包未签名。\n"
             f"独立包 {base}{native.name}\n源码 {base}{source.name}\n")
    sums = "".join(sha(f.read_bytes())+"  "+f.name+"\n" for f in files)
    for name, data in [("guide.txt", guide), ("start-here.txt", notes.encode()),
                       ("release-notes.txt", notes.encode()), ("SHA256SUMS.txt", sums.encode())]:
        save(folder/name, data)
        files.append(folder/name)
    upload_files(root/"shared_data/r2-publisher.json", tag, files)
    for path in files:
        url = base + path.name
        request = urllib.request.Request(url, headers={"User-Agent": f"OneBanana/{tag[1:]} (release verification)"})
        with urllib.request.urlopen(request, timeout=60) as response:
            if response.geturl() != url or response.read(path.stat().st_size+1) != path.read_bytes():
                raise ValueError("Public file verification failed: " + path.name)
        print("Verified", path.name)
    if activate:
        if stable.read_bytes() != prior or git("ls-remote","gitlab","refs/heads/main").split()[0] != head:
            raise ValueError("Stable or main changed during publication")
        manifest["published_at"] = datetime.now(timezone.utc).isoformat()
        with tempfile.NamedTemporaryFile(dir=stable.parent, delete=False) as f:
            f.write(json.dumps(manifest, indent=2).encode())
        os.replace(f.name, stable)
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--archive", type=Path, required=True)
    p.add_argument("--root", type=Path, required=True)
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--activate", action="store_true")
    args = p.parse_args()
    publish(args.archive, args.root, args.source, args.activate)
