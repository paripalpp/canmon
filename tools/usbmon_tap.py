#!/usr/bin/env python3
"""USB レベルでアダプタの通信を覗く (Linux 専用、仮想ポート不要)。

純正ソフトは今まで通り /dev/ttyUSB0 につないだまま、カーネルの usbmon で
CH340 の USB 転送を読み取り、中身のシリアルデータを AT フレームとしてデコードする。
純正ソフトの動作は一切変わらない (中継しないので遅延も出ない)。

準備 (初回のみ、root が必要):
  sudo modprobe usbmon
  sudo mount -t debugfs none /sys/kernel/debug      # すでにマウント済みなら不要

使い方 (root で実行):
  sudo python3 tools/usbmon_tap.py --log tap.log
  → 実行してから純正ソフトでモータに接続する。Ctrl+C で終了。

アダプタは idVendor (既定 1a86 = CH340) から自動で探す。違う場合は --vid か --bus/--dev で指定する。
"""

import argparse
import glob
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from serial_tap import decode_at, describe  # noqa: E402


def find_device(vid: str):
    """(bus, dev) のリスト"""
    found = []
    for d in glob.glob("/sys/bus/usb/devices/*"):
        try:
            if open(f"{d}/idVendor").read().strip().lower() == vid.lower():
                found.append((int(open(f"{d}/busnum").read()), int(open(f"{d}/devnum").read())))
        except OSError:
            pass
    return found


def parse_line(line: str):
    """usbmon テキスト形式の1行から (方向, データ) を取り出す。対象外なら None。

    形式: URBタグ タイムスタンプ(us) イベント(S/C/E) 種別:バス:デバイス:EP ステータス 長さ [= データ(16進の4バイト群)...]
    純正ソフトが送るデータ: Bulk OUT の送信要求 (S)。アダプタから届くデータ: Bulk IN の完了 (C)。
    """
    f = line.split()
    if len(f) < 6:
        return None
    ev, addr = f[2], f[3]
    kind = addr.split(":")[0]
    if kind == "Bo" and ev == "S":
        d = "APP>DEV"
    elif kind == "Bi" and ev == "C":
        d = "DEV>APP"
    else:
        return None
    if "=" not in f:
        return None
    hexs = "".join(f[f.index("=") + 1:])
    try:
        return d, bytes.fromhex(hexs)
    except ValueError:
        return None


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--vid", default="1a86", help="アダプタの idVendor (既定 1a86)")
    ap.add_argument("--bus", type=int)
    ap.add_argument("--dev", type=int)
    ap.add_argument("--log", help="ログファイル (追記)")
    a = ap.parse_args()

    if a.bus is not None and a.dev is not None:
        bus, dev = a.bus, a.dev
    else:
        found = find_device(a.vid)
        if not found:
            sys.exit(f"idVendor={a.vid} の USB デバイスが見つかりません (lsusb で確認し --vid か --bus/--dev で指定)")
        if len(found) > 1:
            sys.exit(f"複数見つかりました {found}。--bus と --dev で指定してください")
        bus, dev = found[0]
    path = f"/sys/kernel/debug/usb/usbmon/{bus}u"
    try:
        src = open(path)
    except FileNotFoundError:
        sys.exit(f"{path} がありません。sudo modprobe usbmon と debugfs のマウントが必要です")
    except PermissionError:
        sys.exit("root 権限が必要です (sudo で実行してください)")

    log = open(a.log, "a", encoding="utf-8") if a.log else None
    t0 = time.time()
    bufs = {"APP>DEV": bytearray(), "DEV>APP": bytearray()}
    tag = f":{bus}:{dev:03d}:"
    print(f"usbmon: bus {bus} device {dev} を監視中 (Ctrl+C で終了)", flush=True)

    def out(d, raw, text):
        line = f"{time.time() - t0:9.3f} {d} {raw.hex()}  {text}"
        print(line, flush=True)
        if log:
            log.write(line + "\n")
            log.flush()

    try:
        for line in src:
            if tag not in line:
                continue
            r = parse_line(line)
            if not r:
                continue
            d, data = r
            buf = bufs[d]
            buf += data
            while True:
                frame, junk = decode_at(buf)
                if junk:
                    out(d, bytes(junk), "(AT形式ではないデータ)")
                if frame is None:
                    break
                out(d, frame, describe(frame))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
