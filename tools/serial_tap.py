#!/usr/bin/env python3
"""シリアルの中継 + ログ (RobStride USB-CAN アダプタ向け)。

MotorStudio などの純正ソフトとアダプタの間に入り、双方向の通信をそのまま中継しながら、
全フレームを時刻付きで記録・デコードする。

  純正ソフト ──(仮想COMポートA)── [このスクリプト] ──(実アダプタ)── CAN

使い方:
  pip install pyserial
  python serial_tap.py --app COM5 --device COM3 --log tap.log      # Windows (com0com の COM5<->COM6 の片方を --app に、純正ソフトは対の COM6 に接続)
  python serial_tap.py --app /dev/pts/5 --device /dev/ttyUSB0       # Linux (socat -d -d pty,raw,echo=0 pty,raw,echo=0 で作った片方)

純正ソフトは「--app の対になっているポート」に接続する。--baud は両側とも同じ (既定 921600)。
"""

import argparse
import sys
import threading
import time

try:
    import serial
except ImportError:
    sys.exit("pyserial が必要です: pip install pyserial")

# RobStride 通信タイプ (拡張ID bit28-24)
TYPES = {
    0: "GetDeviceID", 1: "MotionControl", 2: "Feedback", 3: "Enable", 4: "Stop",
    6: "SetZero", 7: "SetCanID", 17: "ReadParam", 18: "WriteParam", 21: "Fault",
    22: "SaveParams", 23: "SetBaud", 24: "ActiveReport", 25: "SetProtocol",
}


def decode_at(buf: bytearray):
    """バッファ先頭から AT フレームを取り出す。(frame_bytes|None, 捨てたバイト列)"""
    junk = bytearray()
    while True:
        i = buf.find(b"AT")
        if i < 0:
            keep = 1 if buf.endswith(b"A") else 0
            n = len(buf) - keep
            junk += buf[:n]
            del buf[:n]
            return None, junk
        if i:
            junk += buf[:i]
            del buf[:i]
        if len(buf) < 7:
            return None, junk
        dlc = buf[6]
        if dlc > 8:
            junk.append(buf[0])
            del buf[:1]
            continue
        total = 9 + dlc
        if len(buf) < total:
            return None, junk
        if buf[7 + dlc:total] != b"\r\n":
            junk.append(buf[0])
            del buf[:1]
            continue
        frame = bytes(buf[:total])
        del buf[:total]
        return frame, junk


def describe(frame: bytes) -> str:
    reg = int.from_bytes(frame[2:6], "big")
    dlc = frame[6]
    data = frame[7:7 + dlc]
    ext = bool(reg & 4)
    rtr = bool(reg & 2)
    if not ext:
        return f"STD id=0x{reg >> 21:03X} dlc={dlc} {data.hex(' ')}"
    cid = reg >> 3
    typ = (cid >> 24) & 0x1F
    mid = (cid >> 8) & 0xFFFF
    dev = cid & 0xFF
    name = TYPES.get(typ, f"type{typ}")
    return (f"EXT id=0x{cid:08X} [{name}({typ}) data=0x{mid:04X} dev=0x{dev:02X}] "
            f"dlc={dlc}{' RTR' if rtr else ''} data={data.hex(' ')}")


class Tap:
    def __init__(self, log):
        self.t0 = time.time()
        self.log = log
        self.lock = threading.Lock()

    def out(self, tag, raw: bytes, text: str):
        line = f"{time.time() - self.t0:9.3f} {tag} {raw.hex()}  {text}"
        with self.lock:
            print(line, flush=True)
            if self.log:
                self.log.write(line + "\n")
                self.log.flush()


def pump(src, dst, tag, tap: Tap):
    buf = bytearray()
    while True:
        try:
            chunk = src.read(src.in_waiting or 1)
        except Exception as e:  # ポートが閉じられた等
            tap.out(tag, b"", f"読み取り終了: {e}")
            return
        if not chunk:
            continue
        try:
            dst.write(chunk)  # 中継は解析より先に、そのまま通す
            dst.flush()
        except Exception as e:
            tap.out(tag, b"", f"書き込みエラー: {e}")
            return
        buf += chunk
        while True:
            frame, junk = decode_at(buf)
            if junk:
                tap.out(tag, bytes(junk), "(AT形式ではないデータ)")
            if frame is None:
                break
            tap.out(tag, frame, describe(frame))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--app", required=True, help="純正ソフト側 (仮想COMポートの片方)")
    ap.add_argument("--device", required=True, help="実アダプタ (例: COM3, /dev/ttyUSB0)")
    ap.add_argument("--baud", type=int, default=921600)
    ap.add_argument("--log", help="ログファイル (追記)")
    a = ap.parse_args()

    app = serial.Serial(a.app, a.baud, timeout=0.05)
    dev = serial.Serial(a.device, a.baud, timeout=0.05)
    log = open(a.log, "a", encoding="utf-8") if a.log else None
    tap = Tap(log)
    print(f"中継開始: {a.app} <-> {a.device} @ {a.baud}bps  (Ctrl+C で終了)", flush=True)
    th = [
        threading.Thread(target=pump, args=(app, dev, "APP>DEV", tap), daemon=True),
        threading.Thread(target=pump, args=(dev, app, "DEV>APP", tap), daemon=True),
    ]
    for t in th:
        t.start()
    try:
        while all(t.is_alive() for t in th):
            time.sleep(0.2)
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
