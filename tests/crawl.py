"""A broadcast's crawl (文字スーパー): put a synthetic one in, and read one out.

    crawl.py add IN.ts OUT.ts [SECONDS]
    crawl.py read FILE

A crawl is the captions' text on a stream of its own (component tag 0x38 up),
sent as `private_stream_2`: a PES packet with no header, and so with no time.
Nothing ffmpeg writes looks like it, so `add` writes one: the management data
every second, as a broadcast sends it, and one statement at SECONDS (6 if not
said) that stands until something replaces it.

`read` prints a line per packet: seconds from the file's first clock, the PES
stream id, and what it is -- `management`, `line` or `clear`.
"""
import sys

import add_captions as ts

ts.CAPTION_PID = 0x0103
ts.COMPONENT_TAG = 0x38

MANAGEMENT = bytes([0x3F, 0x01, 0x10]) + b"jpn" + bytes([0x80, 0, 0, 0])


def pes(group_id, body):
    head = bytes([group_id << 2, 0, 0]) + len(body).to_bytes(2, "big")
    group = head + body
    payload = bytes([0x81, 0xFF, 0xF0]) + group + ts.crc16(group).to_bytes(2, "big")
    return bytes([0, 0, 1, 0xBF]) + len(payload).to_bytes(2, "big") + payload


def line():
    text = ts.statement(["ニュース速報"])
    unit = bytes([0x1F, 0x20]) + len(text).to_bytes(3, "big") + text
    return bytes([0x3F]) + len(unit).to_bytes(3, "big") + unit


def split(path):
    data = open(path, "rb").read()
    size, lead = (188, 0) if data[188] == 0x47 else (192, 4)
    packets = [data[i + lead:i + lead + 188] for i in range(0, len(data) - size + 1, size)]
    pat = next(p for p in packets if ((p[1] & 0x1F) << 8 | p[2]) == 0 and p[1] & 0x40)
    return packets, ts.parse_pat(pat)


def add(src, dst, at):
    packets, pmt = split(src)
    first = next(ts.pcr_of(p) for p in packets if ts.pcr_of(p) is not None)
    todo = sorted([(s, 0, MANAGEMENT) for s in range(3600)] + [(at, 1, line())], key=lambda t: t[:2])
    out, counter, clock = bytearray(), 0, first
    for p in packets:
        clock = ts.pcr_of(p) or clock
        while (clock - first) / 90000 >= todo[0][0]:
            _, group_id, body = todo.pop(0)
            built, counter = ts.ts_packets(ts.CAPTION_PID, pes(group_id, body), counter)
            out += b"".join(built)
        ours = ((p[1] & 0x1F) << 8 | p[2]) == pmt and p[1] & 0x40
        out += ts.with_caption_stream(p) if ours else p
    open(dst, "wb").write(bytes(out))


def crawl_pid(packets, pmt):
    for p in packets:
        if ((p[1] & 0x1F) << 8 | p[2]) != pmt or not p[1] & 0x40:
            continue
        at = 4 + (1 + p[4] if p[3] & 0x20 else 0)
        s = p[at + 1 + p[at]:]
        i, end = 12 + ((s[10] & 0x0F) << 8 | s[11]), 3 + ((s[1] & 0x0F) << 8 | s[2]) - 4
        while i + 5 <= end:
            pid, n = (s[i + 1] & 0x1F) << 8 | s[i + 2], (s[i + 3] & 0x0F) << 8 | s[i + 4]
            if s[i] == 6 and bytes([0x52, 1, 0x38]) in s[i + 5:i + 5 + n]:
                return pid
            i += 5 + n
    return None


def read(path):
    packets, pmt = split(path)
    # The muxer's own map gives no stream a component tag; the PID is kept.
    pid = crawl_pid(packets, pmt) or ts.CAPTION_PID
    first, clock, held = None, 0, []
    for p in packets:
        pcr = ts.pcr_of(p)
        if pcr is not None:
            first = pcr if first is None else first
            clock = (pcr - first) / 90000
        if ((p[1] & 0x1F) << 8 | p[2]) != pid or not p[3] & 0x10:
            continue
        payload = p[4 + (1 + p[4] if p[3] & 0x20 else 0):]
        if p[1] & 0x40:
            held.append([clock, b""])
        if held:
            held[-1][1] += payload
    for at, b in held:
        # private_stream_2 has the payload straight after its length.
        group = b[9:] if b[3] == 0xBF else b[9 + b[8] + 3:]
        size = group[3] << 8 | group[4]
        assert ts.crc16(group[:5 + size + 2]) == 0, "a data group's CRC does not check"
        what = "management" if (group[0] >> 2) & 0x1F == 0 else "clear" if group[5:5 + size].endswith(b"\x0c") else "line"
        print(f"{at:.2f} 0x{b[3]:02x} {what}")


if __name__ == "__main__":
    if sys.argv[1] == "add":
        add(sys.argv[2], sys.argv[3], float(sys.argv[4]) if len(sys.argv) > 4 else 6.0)
    else:
        read(sys.argv[2])
