#!/usr/bin/env python3
"""Read-only pcap/pcapng triage helper for `baton_tool_run`.

This script was written because the working CTF environment has no tshark,
tcpdump or capinfos. It parses classic pcap in pure Python and falls back to
scapy for pcapng (and only for pcapng). It:

  * never writes to disk (input is opened read-only with mode "rb");
  * never executes anything embedded in the capture;
  * never opens a network connection;
  * bounds packet count, wall time, list sizes and output bytes.

Modes: overview (default), conversations, streams, dns, http, strings.

Examples:
  python3 scripts/tools/pcap_triage.py --file /abs/capture.pcap
  python3 scripts/tools/pcap_triage.py --file capture.pcap --mode dns
  python3 scripts/tools/pcap_triage.py --file capture.pcap --mode streams --top 10
"""
from __future__ import annotations

import argparse
import collections
import datetime
import logging
import os
import re
import socket
import stat
import struct
import sys
import time
import warnings
from typing import Any, Iterator

sys.dont_write_bytecode = True

VERSION = "1.0"

DEFAULT_MAX_PACKETS = 50_000
DEFAULT_MAX_SECONDS = 20.0
DEFAULT_TOP = 20
DEFAULT_MAX_OUTPUT_BYTES = 256 * 1024
MAX_FRAME_BYTES = 16 * 1024 * 1024

MAX_DNS_MESSAGES = 200
MAX_HTTP_MESSAGES = 200
MAX_STREAMS = 2000
MAX_STRINGS = 200
MAX_STRING_LEN = 160
MAX_STRING_SCAN_BYTES = 4096
PREVIEW_BYTES = 600
MAX_DNS_ANSWERS = 8
MAX_DNS_QUESTIONS = 8

DNS_PORTS = {53, 5353, 5355}
HTTP_PORTS = {80, 8080, 8000, 8008, 8081, 8888, 3000, 5000}
HTTP_METHODS = (
    b"GET ",
    b"POST ",
    b"PUT ",
    b"DELETE ",
    b"HEAD ",
    b"OPTIONS ",
    b"PATCH ",
    b"CONNECT ",
    b"TRACE ",
)

# magic bytes -> (struct endianness, timestamp fraction units per second)
PCAP_MAGICS: dict[bytes, tuple[str, int]] = {
    b"\xd4\xc3\xb2\xa1": ("<", 1_000_000),
    b"\xa1\xb2\xc3\xd4": (">", 1_000_000),
    b"\x4d\x3c\xb2\xa1": ("<", 1_000_000_000),
    b"\xa1\xb2\x3c\x4d": (">", 1_000_000_000),
}
PCAPNG_MAGIC = b"\x0a\x0d\x0d\x0a"
VLAN_TPIDS = {0x8100, 0x88A8, 0x9100}

LINKTYPE_NAMES = {
    0: "BSD loopback",
    1: "Ethernet",
    12: "Raw IP (DLT_RAW)",
    101: "Raw IP",
    108: "Loopback",
    113: "Linux SLL",
    228: "Raw IPv4",
    276: "Linux SLL2",
}

QTYPE_NAMES = {
    1: "A",
    2: "NS",
    5: "CNAME",
    6: "SOA",
    12: "PTR",
    15: "MX",
    16: "TXT",
    28: "AAAA",
    33: "SRV",
    35: "NAPTR",
    41: "OPT",
    65: "HTTPS",
    255: "ANY",
}
RCODE_NAMES = {
    0: "NOERROR",
    1: "FORMERR",
    2: "SERVFAIL",
    3: "NXDOMAIN",
    4: "NOTIMP",
    5: "REFUSED",
}

PRINTABLE_ASCII_RE = re.compile(rb"[ -~]{4,}")
PRINTABLE_UTF16LE_RE = re.compile(rb"(?:[ -~]\x00){4,}")

DNS_MAX_MESSAGES_NOTE = f"cap={MAX_DNS_MESSAGES}"
HTTP_MAX_MESSAGES_NOTE = f"cap={MAX_HTTP_MESSAGES}"


class ToolError(Exception):
    """A user-facing error (bad input, unsupported format, unreadable file)."""


def die(message: str) -> None:
    raise ToolError(message)


# ---------------------------------------------------------------------------
# Format probing / bounded streaming readers
# ---------------------------------------------------------------------------


def check_input_file(path: str) -> tuple[str, int]:
    if not path:
        die("缺少 --file 参数")
    try:
        st = os.stat(path)
    except FileNotFoundError:
        die(f"文件不存在：{path}")
    except OSError as exc:
        die(f"无法读取文件 {path}：{exc}")
    if stat.S_ISDIR(st.st_mode):
        die(f"不是普通文件（目录）：{path}")
    if not stat.S_ISREG(st.st_mode):
        die(f"不是普通文件（仅支持普通 pcap/pcapng 文件，拒绝设备/FIFO/套接字）：{path}")
    if st.st_size == 0:
        die(f"文件为空，不是有效 pcap：{path}")
    return os.path.realpath(path), st.st_size


def probe_format(path: str) -> str:
    try:
        with open(path, "rb") as handle:
            head = handle.read(4)
    except OSError as exc:
        die(f"无法读取文件 {path}：{exc}")
    if len(head) < 4:
        die(f"文件过小（{len(head)} 字节），不是有效 pcap")
    if head in PCAP_MAGICS:
        return "pcap"
    if head == PCAPNG_MAGIC:
        return "pcapng"
    die(
        f"不支持的文件格式（magic=0x{head.hex()}）；支持 classic pcap（.pcap）与 pcapng（.pcapng，需要 scapy）。"
        "如为 gzip/zstd/tar 等压缩或封装文件，请先解压再分析"
    )
    raise AssertionError("unreachable")


def iter_classic_pcap(path: str, meta: dict[str, Any]) -> Iterator[tuple[float, bytes, int, int]]:
    with open(path, "rb") as handle:
        header = handle.read(24)
        if len(header) < 24:
            die(f"pcap 文件头不完整（需要 24 字节，实际 {len(header)} 字节）")
        magic = header[:4]
        endian, frac_units = PCAP_MAGICS[magic]
        major, minor, _thiszone, _sigfigs, snaplen, network = struct.unpack(
            endian + "HHiIII", header[4:24]
        )
        if major != 2:
            die(f"不支持的 pcap 版本 {major}.{minor}（仅支持 2.x）")
        linktype = network & 0x0FFFFFFF
        meta["format"] = "pcap"
        meta["linktypes"] = {linktype}
        meta["snaplen"] = snaplen
        meta["pcap_version"] = f"{major}.{minor}"
        offset = 24
        while True:
            record = handle.read(16)
            if not record:
                break
            if len(record) < 16:
                die(
                    f"pcap 记录头在偏移 {offset} 处截断（剩余 {len(record)} 字节，需要 16 字节）；文件可能不完整"
                )
            ts_sec, ts_frac, incl_len, orig_len = struct.unpack(endian + "IIII", record)
            offset += 16
            if incl_len > MAX_FRAME_BYTES:
                die(
                    f"pcap 记录长度异常：偏移 {offset} 处 incl_len={incl_len}，超过上限 {MAX_FRAME_BYTES}；文件损坏或并非 pcap"
                )
            frame = handle.read(incl_len)
            if len(frame) < incl_len:
                die(
                    f"pcap 数据在偏移 {offset} 处截断：需要 {incl_len} 字节，实际仅 {len(frame)} 字节；文件可能不完整"
                )
            offset += incl_len
            yield ts_sec + ts_frac / float(frac_units), frame, orig_len, linktype


def iter_pcapng(path: str, meta: dict[str, Any]) -> Iterator[tuple[float, bytes, int, int]]:
    # Silence scapy's import-time warnings (e.g. getmacbyip) so stderr stays clean.
    logging.getLogger("scapy").setLevel(logging.ERROR)
    warnings.filterwarnings("ignore")
    # scapy creates ~/.cache/scapy and ~/.config/scapy pickle caches on import.
    # Point XDG dirs at /dev/null so this read-only helper never writes to disk
    # (scapy's cache write fails harmlessly and is ignored).
    for xdg_key in ("XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"):
        os.environ[xdg_key] = "/dev/null"
    try:
        from scapy.utils import RawPcapNgReader  # type: ignore
    except Exception as exc:  # pragma: no cover - depends on host packages
        die(
            f"pcapng 需要 scapy（本机未安装或导入失败：{exc}）；请先安装 scapy，"
            "或把捕获转换为 classic pcap 后再分析"
        )
        raise AssertionError("unreachable")
    reader: Any = None
    try:
        reader = RawPcapNgReader(path)
        meta["format"] = "pcapng"
        meta.setdefault("linktypes", set())
        for item in reader:
            raw = bytes(item[0])
            info = item[1]
            linktype = int(getattr(info, "linktype", 1) or 1)
            resolution = int(getattr(info, "tsresol", 1_000_000) or 1_000_000)
            ticks = (int(getattr(info, "tshigh", 0)) << 32) | int(getattr(info, "tslow", 0))
            if resolution & 0x80000000:
                ts = ticks / float(1 << (resolution & 0x7FFFFFFF))
            else:
                ts = ticks / float(resolution)
            wirelen = int(getattr(info, "wirelen", len(raw)) or len(raw))
            meta["linktypes"].add(linktype)
            yield ts, raw, wirelen, linktype
    except ToolError:
        raise
    except Exception as exc:
        die(f"解析 pcapng 失败：{exc}")
    finally:
        if reader is not None:
            try:
                reader.close()
            except Exception:
                pass


def iter_frames(
    path: str, fmt: str, meta: dict[str, Any]
) -> Iterator[tuple[float, bytes, int, int]]:
    if fmt == "pcap":
        return iter_classic_pcap(path, meta)
    return iter_pcapng(path, meta)


# ---------------------------------------------------------------------------
# Link / IP / transport decoding
# ---------------------------------------------------------------------------


def _base(proto: str, l3: str | None = None) -> dict[str, Any]:
    return {
        "proto": proto,
        "conv_proto": None,
        "src_ip": None,
        "dst_ip": None,
        "sport": None,
        "dport": None,
        "payload": b"",
        "l3": l3,
    }


def _strip_link(frame: bytes, linktype: int) -> tuple[bytes | None, int | None]:
    """Return (l3_bytes, ethertype) or (None, None) for an unsupported linktype."""
    if linktype == 1:  # Ethernet
        if len(frame) < 14:
            return b"", None
        ethertype = struct.unpack("!H", frame[12:14])[0]
        l3 = frame[14:]
        hops = 0
        while ethertype in VLAN_TPIDS and hops < 4:
            if len(l3) < 4:
                return b"", None
            ethertype = struct.unpack("!H", l3[2:4])[0]
            l3 = l3[4:]
            hops += 1
        return l3, ethertype
    if linktype in (101, 12, 228):  # Raw IP
        if not frame:
            return b"", None
        version = frame[0] >> 4
        if version == 4:
            return frame, 0x0800
        if version == 6:
            return frame, 0x86DD
        return frame, None
    if linktype == 113:  # Linux cooked capture v1
        if len(frame) < 16:
            return b"", None
        return frame[16:], struct.unpack("!H", frame[14:16])[0]
    if linktype == 276:  # Linux cooked capture v2
        if len(frame) < 20:
            return b"", None
        return frame[20:], struct.unpack("!H", frame[0:2])[0]
    if linktype in (0, 108):  # BSD loopback / DLT_LOOP family header
        if len(frame) < 4:
            return b"", None
        family_le = struct.unpack("<I", frame[:4])[0]
        family_be = struct.unpack(">I", frame[:4])[0]
        family = family_le if family_le in (2, 10, 24, 28, 30) else family_be
        if family == 2:
            return frame[4:], 0x0800
        if family in (10, 24, 28, 30):
            return frame[4:], 0x86DD
        return frame[4:], None
    return None, None


def _decode_tcp(base: dict[str, Any], body: bytes) -> dict[str, Any]:
    if len(body) < 4:
        base.update(proto="tcp", conv_proto="tcp")
        return base
    sport, dport = struct.unpack("!HH", body[:4])
    base.update(proto="tcp", conv_proto="tcp", sport=sport, dport=dport)
    if len(body) < 20:
        return base
    data_offset = (body[12] >> 4) * 4
    if data_offset < 20 or data_offset > len(body):
        return base
    base["payload"] = body[data_offset:]
    return base


def _decode_udp(base: dict[str, Any], body: bytes) -> dict[str, Any]:
    if len(body) < 4:
        base.update(proto="udp", conv_proto="udp")
        return base
    sport, dport = struct.unpack("!HH", body[:4])
    base.update(proto="udp", conv_proto="udp", sport=sport, dport=dport)
    if len(body) < 8:
        return base
    udp_len = struct.unpack("!H", body[4:6])[0]
    end = min(len(body), udp_len) if udp_len >= 8 else len(body)
    base["payload"] = body[8:end]
    return base


def _decode_l4(base: dict[str, Any], proto_num: int, body: bytes, ipv6: bool) -> dict[str, Any]:
    if proto_num == 6:
        return _decode_tcp(base, body)
    if proto_num == 17:
        return _decode_udp(base, body)
    if proto_num == 1 and not ipv6:
        base.update(proto="icmp", conv_proto="icmp", payload=body)
        return base
    if proto_num == 58 and ipv6:
        base.update(proto="icmpv6", conv_proto="icmpv6", payload=body)
        return base
    if proto_num == 2 and not ipv6:
        base.update(proto="igmp")
        return base
    if proto_num == 47:
        base.update(proto="gre")
        return base
    if proto_num == 50:
        base.update(proto="esp")
        return base
    if proto_num == 51:
        base.update(proto="ah")
        return base
    base.update(proto="ipv6-other" if ipv6 else "ipv4-other", conv_proto="ipv6" if ipv6 else "ipv4")
    return base


def _decode_ipv4(data: bytes) -> dict[str, Any]:
    if len(data) < 20 or (data[0] >> 4) != 4:
        return _base("ipv4-other", "ipv4")
    ihl = (data[0] & 0x0F) * 4
    if ihl < 20 or len(data) < ihl:
        return _base("ipv4-other", "ipv4")
    total_len = struct.unpack("!H", data[2:4])[0]
    proto_num = data[9]
    src = socket.inet_ntoa(data[12:16])
    dst = socket.inet_ntoa(data[16:20])
    frag_field = struct.unpack("!H", data[6:8])[0]
    frag_offset = (frag_field & 0x1FFF) * 8
    end = min(len(data), total_len) if total_len >= ihl else len(data)
    body = data[ihl:end]
    base: dict[str, Any] = {
        "proto": "ipv4-other",
        "conv_proto": None,
        "src_ip": src,
        "dst_ip": dst,
        "sport": None,
        "dport": None,
        "payload": b"",
        "l3": "ipv4",
    }
    if frag_offset > 0:
        # Non-first fragment has no L4 header; still record the IP conversation.
        base.update(proto="ipv4-fragment", conv_proto="ipv4")
        return base
    return _decode_l4(base, proto_num, body, ipv6=False)


def _decode_ipv6(data: bytes) -> dict[str, Any]:
    if len(data) < 40 or (data[0] >> 4) != 6:
        return _base("ipv6-other", "ipv6")
    payload_len = struct.unpack("!H", data[4:6])[0]
    next_header = data[6]
    src = socket.inet_ntop(socket.AF_INET6, data[8:24])
    dst = socket.inet_ntop(socket.AF_INET6, data[24:40])
    end = min(len(data), 40 + payload_len) if payload_len else len(data)
    body = data[40:end]
    offset = 0
    fragmented = False
    for _ in range(8):
        if next_header in (0, 43, 60):  # hop-by-hop, routing, destination options
            if len(body) - offset < 2:
                break
            nxt = body[offset]
            header_len = (body[offset + 1] + 1) * 8
            if header_len < 8 or offset + header_len > len(body):
                break
            next_header = nxt
            offset += header_len
        elif next_header == 44:  # fragment header
            if len(body) - offset < 8:
                break
            nxt = body[offset]
            frag_field = struct.unpack("!H", body[offset + 2 : offset + 4])[0]
            if (frag_field & 0xFFF8) != 0:
                fragmented = True
            next_header = nxt
            offset += 8
            if fragmented:
                break
        elif next_header == 51:  # authentication header
            if len(body) - offset < 2:
                break
            nxt = body[offset]
            header_len = (body[offset + 1] + 2) * 4
            if offset + header_len > len(body):
                break
            next_header = nxt
            offset += header_len
        else:
            break
    base: dict[str, Any] = {
        "proto": "ipv6-other",
        "conv_proto": None,
        "src_ip": src,
        "dst_ip": dst,
        "sport": None,
        "dport": None,
        "payload": b"",
        "l3": "ipv6",
    }
    if fragmented:
        base.update(proto="ipv6-fragment", conv_proto="ipv6")
        return base
    return _decode_l4(base, next_header, body[offset:], ipv6=True)


def decode_frame(frame: bytes, linktype: int) -> dict[str, Any]:
    """Decode one captured frame into a small, bounded metadata dict."""
    l3, ethertype = _strip_link(frame, linktype)
    if l3 is None:
        return _base("linktype-unsupported")
    if ethertype == 0x0800:
        return _decode_ipv4(l3)
    if ethertype == 0x86DD:
        return _decode_ipv6(l3)
    if ethertype == 0x0806:
        return _base("arp")
    return _base("other")


# ---------------------------------------------------------------------------
# DNS parsing (pure Python; supports compression pointers + common RR types)
# ---------------------------------------------------------------------------


def _safe_ascii(raw: bytes, max_len: int = 120) -> str:
    out: list[str] = []
    for byte in raw:
        if 32 <= byte < 127 and byte != 92:
            out.append(chr(byte))
        else:
            out.append(f"\\x{byte:02x}")
        if len(out) >= max_len:
            break
    return "".join(out)


def _safe_line(raw: bytes, max_len: int = 300) -> str:
    """Render untrusted packet text on one terminal-safe line."""
    out: list[str] = []
    for byte in raw:
        if 32 <= byte < 127 and byte != 127:
            out.append(chr(byte))
        elif byte in (9, 10, 13):
            out.append(" ")
        else:
            out.append(".")
        if len(out) >= max_len:
            out.append("...")
            break
    return "".join(out).strip()


def _read_dns_name(data: bytes, offset: int) -> tuple[str, int]:
    labels: list[str] = []
    cur = offset
    end_offset = offset
    jumped = False
    jumps = 0
    while True:
        if cur < 0 or cur >= len(data):
            raise ValueError("DNS 名称越界")
        length = data[cur]
        if length == 0:
            cur += 1
            if not jumped:
                end_offset = cur
            break
        if (length & 0xC0) == 0xC0:
            if cur + 1 >= len(data):
                raise ValueError("DNS 压缩指针截断")
            pointer = ((length & 0x3F) << 8) | data[cur + 1]
            if not jumped:
                end_offset = cur + 2
            jumps += 1
            if jumps > 20:
                raise ValueError("DNS 压缩指针循环")
            cur = pointer
            jumped = True
            continue
        if (length & 0xC0) != 0:
            raise ValueError("DNS 标签长度非法")
        cur += 1
        if cur + length > len(data):
            raise ValueError("DNS 标签截断")
        labels.append(_safe_ascii(data[cur : cur + length]))
        cur += length
        if not jumped:
            end_offset = cur
        if len(labels) >= 32:
            labels.append("...")
            break
    return (".".join(labels) if labels else "."), end_offset


def _qtype_name(value: int) -> str:
    return QTYPE_NAMES.get(value, f"TYPE{value}")


def _rcode_name(value: int) -> str:
    return RCODE_NAMES.get(value, f"RCODE{value}")


def _decode_dns_rdata(data: bytes, rdata_offset: int, rdata: bytes, rtype: int) -> str:
    if rtype == 1 and len(rdata) == 4:
        return socket.inet_ntoa(rdata)
    if rtype == 28 and len(rdata) == 16:
        return socket.inet_ntop(socket.AF_INET6, rdata)
    if rtype in (2, 5, 12):  # NS / CNAME / PTR
        try:
            name, _ = _read_dns_name(data, rdata_offset)
            return name
        except ValueError:
            return f"<invalid:{len(rdata)}B>"
    if rtype == 15 and len(rdata) >= 3:  # MX
        preference = struct.unpack("!H", rdata[:2])[0]
        try:
            name, _ = _read_dns_name(data, rdata_offset + 2)
            return f"{preference} {name}"
        except ValueError:
            return f"<invalid:{len(rdata)}B>"
    if rtype == 33 and len(rdata) >= 7:  # SRV
        priority, weight, port = struct.unpack("!HHH", rdata[:6])
        try:
            target, _ = _read_dns_name(data, rdata_offset + 6)
            return f"{priority} {weight} {port} {target}"
        except ValueError:
            return f"<invalid:{len(rdata)}B>"
    if rtype == 16:  # TXT
        parts: list[str] = []
        pos = 0
        while pos < len(rdata) and len(parts) < 8:
            size = rdata[pos]
            pos += 1
            chunk = rdata[pos : pos + size]
            pos += size
            parts.append('"' + _safe_ascii(chunk, 80) + '"')
        return " ".join(parts) if parts else '""'
    if rtype == 6 and len(rdata) >= 2:  # SOA
        try:
            mname, pos = _read_dns_name(data, rdata_offset)
            rname, pos = _read_dns_name(data, pos)
            return f"{mname} {rname} (soa)"
        except ValueError:
            return f"<invalid:{len(rdata)}B>"
    preview = _safe_ascii(rdata[:24], 60)
    return f"<{_qtype_name(rtype)} len={len(rdata)} hex={preview}>"


def parse_dns(payload: bytes, *, tcp: bool) -> dict[str, Any] | None:
    data = payload
    if tcp:
        if len(data) < 2:
            return None
        msg_len = struct.unpack("!H", data[:2])[0]
        data = data[2 : 2 + msg_len]
        if len(data) < 12:
            return None
    if len(data) < 12:
        return None
    ident, flags, qdcount, ancount, _nscount, _arcount = struct.unpack("!HHHHHH", data[:12])
    qr = (flags >> 15) & 1
    opcode = (flags >> 11) & 0x0F
    rcode = flags & 0x0F
    offset = 12
    questions: list[tuple[str, int, int]] = []
    for _ in range(min(qdcount, MAX_DNS_QUESTIONS)):
        name, offset = _read_dns_name(data, offset)
        if offset + 4 > len(data):
            break
        qtype, qclass = struct.unpack("!HH", data[offset : offset + 4])
        offset += 4
        questions.append((name, qtype, qclass))
    answers: list[tuple[str, int, int, str]] = []
    for _ in range(min(ancount, MAX_DNS_ANSWERS)):
        name, offset = _read_dns_name(data, offset)
        if offset + 10 > len(data):
            break
        rtype, _rclass, ttl, rdlength = struct.unpack("!HHIH", data[offset : offset + 10])
        offset += 10
        if offset + rdlength > len(data):
            break
        rdata = data[offset : offset + rdlength]
        rdata_offset = offset
        offset += rdlength
        try:
            rendered = _decode_dns_rdata(data, rdata_offset, rdata, rtype)
        except Exception:
            rendered = f"<invalid:{rdlength}B>"
        answers.append((name, rtype, ttl, rendered))
    return {
        "id": ident,
        "qr": qr,
        "opcode": opcode,
        "rcode": rcode,
        "questions": questions,
        "answers": answers,
    }


def format_dns(record: dict[str, Any], src: str, dst: str, transport: str) -> str:
    qtext = ", ".join(
        f"{_qtype_name(qtype)} {name}" for name, qtype, _qclass in record["questions"]
    ) or "-"
    ident = f"0x{record['id']:04x}"
    if record["qr"] == 0:
        line = f"- {src} -> {dst} [{transport}] QUERY id={ident} {qtext}"
    else:
        answers = "; ".join(
            f"{name} {_qtype_name(rtype)} {rendered} ttl={ttl}"
            for name, rtype, ttl, rendered in record["answers"]
        ) or "-"
        line = (
            f"- {src} -> {dst} [{transport}] RESPONSE id={ident} "
            f"{_rcode_name(record['rcode'])} {qtext} answers: {answers}"
        )
    return line[:600]


# ---------------------------------------------------------------------------
# HTTP parsing (per TCP payload; not a full TCP reassembler)
# ---------------------------------------------------------------------------


def _http_header_map(head: bytes) -> dict[str, str]:
    headers: dict[str, str] = {}
    interesting = {
        "host",
        "content-type",
        "content-length",
        "location",
        "server",
        "user-agent",
        "transfer-encoding",
    }
    for raw_line in head.split(b"\n")[1:40]:
        line = raw_line.rstrip(b"\r")
        if not line:
            break
        if b":" not in line:
            continue
        key_raw, value_raw = line.split(b":", 1)
        key = key_raw.decode("latin-1", "replace").strip().lower()
        if key in interesting and key not in headers:
            headers[key] = _safe_line(value_raw.strip(), 160)
    return headers


def parse_http(payload: bytes) -> dict[str, Any] | None:
    if not payload:
        return None
    head = payload[:8192]
    is_response = head.startswith(b"HTTP/")
    if not is_response and not any(head.startswith(method) for method in HTTP_METHODS):
        return None
    first_end = head.find(b"\n")
    if first_end < 0:
        return None
    first_line = _safe_line(head[:first_end].rstrip(b"\r"), 300)
    if not first_line:
        return None
    headers = _http_header_map(head)
    if is_response:
        parts = first_line.split(" ", 2)
        status = parts[1] if len(parts) > 1 else "?"
        reason = parts[2] if len(parts) > 2 else ""
        return {
            "kind": "response",
            "first_line": first_line,
            "status": status,
            "reason": reason,
            "headers": headers,
        }
    parts = first_line.split(" ", 2)
    method = parts[0] if parts else "?"
    target = parts[1] if len(parts) > 1 else ""
    version = parts[2] if len(parts) > 2 else ""
    return {
        "kind": "request",
        "first_line": first_line,
        "method": method,
        "target": target,
        "version": version,
        "headers": headers,
    }


def format_http(record: dict[str, Any], src: str, dst: str) -> str:
    headers = record["headers"]
    extras: list[str] = []
    for key in ("host", "content_type", "content_length", "transfer_encoding", "location", "server"):
        value = headers.get(key.replace("_", "-"))
        if value:
            extras.append(f"{key}={value}")
    suffix = (" " + " ".join(extras)) if extras else ""
    if record["kind"] == "request":
        line = f"- {src} -> {dst} REQUEST {record['first_line']}{suffix}"
    else:
        line = f"- {src} -> {dst} RESPONSE {record['first_line']}{suffix}"
    return line[:600]


# ---------------------------------------------------------------------------
# Aggregation
# ---------------------------------------------------------------------------


def _fmt_ep(ip: str | None, port: int | None) -> str:
    if ip is None:
        return "?"
    if port is None:
        return ip
    if ":" in ip:
        return f"[{ip}]:{port}"
    return f"{ip}:{port}"


def _ep_key(ip: str | None, port: int | None) -> tuple[str, int]:
    return (ip or "", -1 if port is None else port)


def _fmt_ts(ts: float) -> str:
    try:
        dt = datetime.datetime.fromtimestamp(ts, datetime.timezone.utc)
        return dt.strftime("%Y-%m-%dT%H:%M:%S.") + f"{dt.microsecond // 1000:03d}Z"
    except (OverflowError, OSError, ValueError):
        return f"{ts:.6f}s"


def _preview_text(data: bytes, max_len: int = 240) -> tuple[str, float]:
    """Return (printable-ish preview, printable_ratio)."""
    if not data:
        return "", 0.0
    sample = data[:PREVIEW_BYTES]
    printable = sum(1 for byte in sample if 32 <= byte < 127 or byte in (9, 10, 13))
    ratio = printable / len(sample)
    out: list[str] = []
    for byte in sample[:max_len]:
        if 32 <= byte < 127:
            out.append(chr(byte))
        elif byte in (9, 10, 13):
            out.append(" ")
        else:
            out.append(".")
    return "".join(out).strip(), ratio


class Stats:
    def __init__(self, *, mode: str, top: int, max_packets: int, max_seconds: float) -> None:
        self.mode = mode
        self.top = top
        self.max_packets = max_packets
        self.max_seconds = max_seconds
        self.packets = 0
        self.captured_bytes = 0
        self.first_ts: float | None = None
        self.last_ts: float | None = None
        self.proto: dict[str, list[int]] = collections.defaultdict(lambda: [0, 0])
        self.convs: dict[tuple[Any, ...], dict[str, Any]] = {}
        self.streams: dict[tuple[Any, ...], dict[str, Any]] = {}
        self.stream_total = 0
        self.dns_queries = 0
        self.dns_responses = 0
        self.dns_rcodes: collections.Counter[int] = collections.Counter()
        self.dns_domains: collections.Counter[str] = collections.Counter()
        self.dns_messages: list[tuple[str, str]] = []
        self.dns_parse_errors = 0
        self.http_requests = 0
        self.http_responses = 0
        self.http_statuses: collections.Counter[str] = collections.Counter()
        self.http_hosts: collections.Counter[str] = collections.Counter()
        self.http_messages: list[tuple[str, str]] = []
        self.http_parse_errors = 0
        self.strings: list[tuple[str, str]] = []
        self.strings_seen: set[str] = set()
        self.strings_limit_reached = False
        self.collect_streams = mode == "streams"
        self.collect_strings = mode == "strings"
        self.reached: set[str] = set()
        self.unsupported_linktypes: set[int] = set()
        self.saw_any = False

    # -- per-packet accumulation ------------------------------------------------
    def add_packet(self, ts: float, frame: bytes, linktype: int) -> None:
        self.saw_any = True
        self.packets += 1
        self.captured_bytes += len(frame)
        if self.first_ts is None or ts < self.first_ts:
            self.first_ts = ts
        if self.last_ts is None or ts > self.last_ts:
            self.last_ts = ts
        decoded = decode_frame(frame, linktype)
        proto = decoded["proto"]
        if proto == "linktype-unsupported":
            self.unsupported_linktypes.add(linktype)
            proto = "linktype-unknown"
        bucket = self.proto[proto]
        bucket[0] += 1
        bucket[1] += len(frame)

        src_ip = decoded["src_ip"]
        dst_ip = decoded["dst_ip"]
        sport = decoded["sport"]
        dport = decoded["dport"]
        conv_proto = decoded["conv_proto"]
        payload: bytes = decoded["payload"]
        src_ep = _fmt_ep(src_ip, sport) if src_ip is not None else None
        dst_ep = _fmt_ep(dst_ip, dport) if dst_ip is not None else None

        if src_ip is not None and dst_ip is not None and conv_proto:
            # Bidirectional conversation (direction-normalized).
            a, b = sorted((_ep_key(src_ip, sport), _ep_key(dst_ip, dport)))
            key = (conv_proto, a, b)
            conv = self.convs.get(key)
            if conv is None:
                conv = {
                    "proto": conv_proto,
                    "a": _fmt_ep(*a) if a[1] >= 0 else a[0],
                    "b": _fmt_ep(*b) if b[1] >= 0 else b[0],
                    "packets": 0,
                    "bytes": 0,
                    "first_ts": ts,
                    "last_ts": ts,
                }
                self.convs[key] = conv
            conv["packets"] += 1
            conv["bytes"] += len(frame)
            if ts < conv["first_ts"]:
                conv["first_ts"] = ts
            if ts > conv["last_ts"]:
                conv["last_ts"] = ts

        if self.collect_streams and conv_proto in ("tcp", "udp") and src_ep and dst_ep:
            stream_key = (conv_proto, src_ep, dst_ep)
            stream = self.streams.get(stream_key)
            if stream is None:
                self.stream_total += 1
                if len(self.streams) < MAX_STREAMS:
                    stream = {
                        "proto": conv_proto,
                        "src": src_ep,
                        "dst": dst_ep,
                        "packets": 0,
                        "bytes": 0,
                        "payload_bytes": 0,
                        "preview": bytearray(),
                    }
                    self.streams[stream_key] = stream
            if stream is not None:
                stream["packets"] += 1
                stream["bytes"] += len(frame)
                if payload:
                    stream["payload_bytes"] += len(payload)
                    if len(stream["preview"]) < PREVIEW_BYTES:
                        take = PREVIEW_BYTES - len(stream["preview"])
                        stream["preview"].extend(payload[:take])

        # DNS over UDP/TCP port 53 (also mDNS/LLMNR).
        if conv_proto in ("tcp", "udp") and payload:
            sport_i = sport or 0
            dport_i = dport or 0
            if sport_i in DNS_PORTS or dport_i in DNS_PORTS:
                try:
                    record = parse_dns(payload, tcp=(conv_proto == "tcp"))
                except Exception:
                    record = None
                if record is not None:
                    if record["qr"]:
                        self.dns_responses += 1
                        self.dns_rcodes[record["rcode"]] += 1
                    else:
                        self.dns_queries += 1
                        for name, _qtype, _qclass in record["questions"]:
                            self.dns_domains[name] += 1
                    if len(self.dns_messages) < MAX_DNS_MESSAGES:
                        transport = "tcp" if conv_proto == "tcp" else "udp"
                        self.dns_messages.append(
                            (transport, format_dns(record, src_ep or "?", dst_ep or "?", transport))
                        )
                else:
                    self.dns_parse_errors += 1

        # HTTP over TCP payloads (port heuristics + first-line sniffing).
        if conv_proto == "tcp" and payload:
            sport_i = sport or 0
            dport_i = dport or 0
            sniff = payload[:16]
            if (
                sport_i in HTTP_PORTS
                or dport_i in HTTP_PORTS
                or sniff.startswith(b"HTTP/")
                or any(sniff.startswith(method) for method in HTTP_METHODS)
            ):
                try:
                    record = parse_http(payload)
                except Exception:
                    record = None
                    self.http_parse_errors += 1
                if record is not None:
                    if record["kind"] == "request":
                        self.http_requests += 1
                        host = record["headers"].get("host")
                        if host:
                            self.http_hosts[host] += 1
                    else:
                        self.http_responses += 1
                        status = record["status"]
                        if len(status) == 3 and status.isdigit():
                            self.http_statuses[status] += 1
                    if len(self.http_messages) < MAX_HTTP_MESSAGES:
                        self.http_messages.append(
                            (record["kind"], format_http(record, src_ep or "?", dst_ep or "?"))
                        )

        if self.collect_strings and not self.strings_limit_reached:
            if payload:
                scan = payload[:MAX_STRING_SCAN_BYTES]
            elif proto in ("arp", "other", "linktype-unknown"):
                scan = frame[:MAX_STRING_SCAN_BYTES]
            else:
                scan = b""
            context = (
                f"{decoded['proto']} {src_ep} -> {dst_ep}"
                if src_ep and dst_ep
                else decoded["proto"]
            )
            self._add_strings(scan, context)
            if payload:
                self._add_strings(payload[:MAX_STRING_SCAN_BYTES], context, utf16=True)

    def _add_strings(self, data: bytes, context: str, *, utf16: bool = False) -> None:
        if not data or self.strings_limit_reached:
            return
        patterns = [PRINTABLE_ASCII_RE]
        if utf16:
            patterns.append(PRINTABLE_UTF16LE_RE)
        for pattern in patterns:
            for match in pattern.finditer(data):
                if self.strings_limit_reached:
                    return
                raw = match.group(0)
                if pattern is PRINTABLE_UTF16LE_RE:
                    raw = raw[::2]
                text = raw.decode("ascii", "replace")[:MAX_STRING_LEN]
                if text in self.strings_seen:
                    continue
                self.strings_seen.add(text)
                self.strings.append((context, text))
                if len(self.strings) >= MAX_STRINGS:
                    self.strings_limit_reached = True
                    return


# ---------------------------------------------------------------------------
# Rendering
# ---------------------------------------------------------------------------


def _sorted_protocols(stats: Stats) -> list[tuple[str, int, int]]:
    return sorted(
        ((name, counts[0], counts[1]) for name, counts in stats.proto.items()),
        key=lambda item: (-item[1], -item[2], item[0]),
    )


def _sorted_convs(stats: Stats) -> list[dict[str, Any]]:
    return sorted(
        stats.convs.values(),
        key=lambda conv: (-conv["packets"], -conv["bytes"], conv["proto"], conv["a"], conv["b"]),
    )


def _render_header(stats: Stats, meta: dict[str, Any], *, display_path: str, file_size: int) -> list[str]:
    lines: list[str] = []
    lines.append(f"pcap_triage mode={stats.mode} version={VERSION}")
    lines.append(f"file: {display_path} ({file_size} bytes)")
    format_label = meta.get("format", "?")
    lines.append(f"format: {format_label}")
    linktypes = sorted(meta.get("linktypes") or [])
    linktype_text = ", ".join(
        f"{lt} ({LINKTYPE_NAMES.get(lt, 'unknown')})" for lt in linktypes
    ) or "?"
    extra = ""
    if meta.get("pcap_version"):
        extra = f"; pcap_version={meta['pcap_version']}"
    if meta.get("snaplen") is not None:
        extra += f"; snaplen={meta['snaplen']}"
    lines.append(f"linktypes: {linktype_text}{extra}")
    lines.append(
        f"packets: {stats.packets} processed; captured_bytes={stats.captured_bytes}"
    )
    if stats.first_ts is None or stats.last_ts is None:
        lines.append("time_range: n/a")
    else:
        duration = max(0.0, stats.last_ts - stats.first_ts)
        lines.append(
            f"time_range: {_fmt_ts(stats.first_ts)} .. {_fmt_ts(stats.last_ts)} (duration={duration:.3f}s)"
        )
    reached = sorted(stats.reached)
    lines.append(
        f"limits: max_packets={stats.max_packets} max_seconds={stats.max_seconds:g} top={stats.top}; "
        f"reached={','.join(reached) if reached else 'none'}"
    )
    if reached:
        lines.append(
            "limit_note: 已到上限，未读取全部数据；结果仍可作为线索，但不要据此判定“不存在/无流量”。"
        )
    if stats.unsupported_linktypes:
        codes = ",".join(str(lt) for lt in sorted(stats.unsupported_linktypes))
        lines.append(
            f"linktype_note: 未解析 linktype {codes} 的 L3/L4（仍计入包数/时间/字节）；可先确认链路类型或用 scapy 分析"
        )
    lines.append("protocols:")
    protocols = _sorted_protocols(stats)
    if not protocols:
        lines.append("  (none)")
    for name, packets, bytes_count in protocols:
        pct = (100.0 * packets / stats.packets) if stats.packets else 0.0
        lines.append(f"  {name}: {packets} packets, {bytes_count} bytes ({pct:.1f}%)")
    return lines


def _render_dns_summary(stats: Stats) -> str:
    total = stats.dns_queries + stats.dns_responses
    if total == 0:
        return "dns_summary: queries=0 responses=0"
    rcodes = ", ".join(
        f"{_rcode_name(code)}:{count}" for code, count in sorted(stats.dns_rcodes.items())
    ) or "-"
    domains = ", ".join(
        f"{name}({count})" for name, count in stats.dns_domains.most_common(8)
    ) or "-"
    line = f"dns_summary: queries={stats.dns_queries} responses={stats.dns_responses} rcodes={rcodes}; domains={domains}"
    if stats.dns_parse_errors:
        line += f"; parse_errors={stats.dns_parse_errors}"
    return line


def _render_http_summary(stats: Stats) -> str:
    total = stats.http_requests + stats.http_responses
    if total == 0:
        return "http_summary: requests=0 responses=0"
    statuses = ", ".join(
        f"{code}:{count}" for code, count in sorted(stats.http_statuses.items())
    ) or "-"
    hosts = ", ".join(
        f"{host}({count})" for host, count in stats.http_hosts.most_common(8)
    ) or "-"
    line = f"http_summary: requests={stats.http_requests} responses={stats.http_responses} statuses={statuses}; hosts={hosts}"
    if stats.http_parse_errors:
        line += f"; parse_errors={stats.http_parse_errors}"
    return line


def _render_convs(stats: Stats, *, limit: int, heading: str) -> list[str]:
    convs = _sorted_convs(stats)
    lines = [f"{heading} ({min(limit, len(convs))} of {len(convs)}):"]
    if not convs:
        lines.append("  (none)")
        return lines
    for index, conv in enumerate(convs[:limit], 1):
        duration = max(0.0, conv["last_ts"] - conv["first_ts"])
        lines.append(
            f"  {index}. {conv['proto']} {conv['a']} <-> {conv['b']} "
            f"packets={conv['packets']} bytes={conv['bytes']} duration={duration:.3f}s"
        )
    return lines


def _render_dns(stats: Stats) -> list[str]:
    total = stats.dns_queries + stats.dns_responses
    lines = [_render_dns_summary(stats)]
    if total == 0:
        lines.append("dns_messages: (none on UDP/TCP ports 53/5353/5355)")
        return lines
    shown = len(stats.dns_messages)
    lines.append(f"dns_messages ({shown} of {total}; {DNS_MAX_MESSAGES_NOTE}):")
    for _transport, line in stats.dns_messages:
        lines.append("  " + line)
    if total > shown:
        lines.append(f"  ... ({total - shown} more messages not stored; narrow with --max-packets or filters)")
    return lines


def _render_http(stats: Stats) -> list[str]:
    total = stats.http_requests + stats.http_responses
    lines = [_render_http_summary(stats)]
    if total == 0:
        lines.append("http_messages: (none; HTTP sniffing covers common ports and request/status first lines)")
        return lines
    shown = len(stats.http_messages)
    lines.append(f"http_messages ({shown} of {total}; {HTTP_MAX_MESSAGES_NOTE}):")
    for _kind, line in stats.http_messages:
        lines.append("  " + line)
    if total > shown:
        lines.append(f"  ... ({total - shown} more messages not stored; narrow with --max-packets)")
    return lines


def _render_streams(stats: Stats) -> list[str]:
    streams = sorted(
        stats.streams.values(),
        key=lambda stream: (
            -stream["payload_bytes"],
            -stream["packets"],
            -stream["bytes"],
            stream["proto"],
            stream["src"],
            stream["dst"],
        ),
    )
    lines = [
        f"streams (top {min(stats.top, len(streams))} of {stats.stream_total} directional flows; "
        "payload preview capped, no full TCP reassembly):"
    ]
    if len(streams) < stats.stream_total:
        lines.append(
            f"  note: stored {len(streams)} of {stats.stream_total} flows (stored cap={MAX_STREAMS}); narrow with --max-packets"
        )
    if not streams:
        lines.append("  (none for TCP/UDP)")
        return lines
    for index, stream in enumerate(streams[: stats.top], 1):
        preview, ratio = _preview_text(bytes(stream["preview"]))
        lines.append(
            f"  {index}. {stream['proto']} {stream['src']} -> {stream['dst']} "
            f"packets={stream['packets']} bytes={stream['bytes']} payload={stream['payload_bytes']}"
        )
        if preview:
            lines.append(f"     preview: {preview}")
        if stream["payload_bytes"] and ratio < 0.4:
            first = bytes(stream["preview"])[:64]
            lines.append(f"     hex: {first.hex()}")
    return lines


def _render_strings(stats: Stats) -> list[str]:
    lines = [
        f"strings (unique={len(stats.strings)}, cap={MAX_STRINGS}, "
        f"truncated={str(stats.strings_limit_reached).lower()}; ASCII>=4 + UTF-16LE):"
    ]
    if not stats.strings:
        lines.append("  (none)")
        return lines
    for context, text in stats.strings:
        lines.append(f"  - [{context}] {text}")
    if stats.strings_limit_reached:
        lines.append(f"  ... (reached cap {MAX_STRINGS}; use bash with --max-packets / narrower file)")
    return lines


def render(stats: Stats, meta: dict[str, Any], *, display_path: str, file_size: int) -> str:
    lines = _render_header(stats, meta, display_path=display_path, file_size=file_size)
    mode = stats.mode
    if mode == "overview":
        lines.extend(_render_convs(stats, limit=min(10, stats.top), heading="top_conversations"))
        lines.append(_render_dns_summary(stats))
        lines.append(_render_http_summary(stats))
        lines.append(
            "next_steps: conversations=全部会话; streams=按方向载荷预览; dns=http 摘要; strings=可打印字符串"
        )
    elif mode == "conversations":
        lines.extend(_render_convs(stats, limit=stats.top, heading="conversations"))
    elif mode == "streams":
        lines.extend(_render_streams(stats))
    elif mode == "dns":
        lines.extend(_render_dns(stats))
    elif mode == "http":
        lines.extend(_render_http(stats))
    elif mode == "strings":
        lines.extend(_render_strings(stats))
    else:  # pragma: no cover - argparse restricts choices
        die(f"不支持的 mode：{mode}")
    return "\n".join(lines) + "\n"


def bound_output(text: str, max_bytes: int) -> str:
    raw = text.encode("utf-8", "replace")
    if len(raw) <= max_bytes:
        return text
    marker = f"\n[output truncated: limit={max_bytes} bytes; narrow with --max-packets/--top or a specific --mode]\n"
    keep = max(0, max_bytes - len(marker.encode("utf-8")))
    clipped = raw[:keep].decode("utf-8", "ignore")
    return clipped + marker


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="pcap_triage.py",
        description=(
            "Read-only pcap/pcapng triage (overview/conversations/streams/dns/http/strings). "
            "No disk writes, no network access, no execution of capture contents."
        ),
        epilog=(
            "Modes: overview (default; file/packet/time/protocol/top conversations + DNS/HTTP summary), "
            "conversations, streams, dns, http, strings. "
            "Classic pcap is parsed in pure Python; pcapng requires scapy. "
            "Output is bounded (default 256 KiB) and the tool layer adds a 1 MiB cap."
        ),
    )
    parser.add_argument("--file", required=True, help="pcap/pcapng path (absolute, or relative to cwd); opened read-only")
    parser.add_argument(
        "--mode",
        default="overview",
        choices=["overview", "conversations", "streams", "dns", "http", "strings"],
        help="triage mode (default: overview)",
    )
    parser.add_argument(
        "--max-packets",
        type=int,
        default=DEFAULT_MAX_PACKETS,
        help=f"stop after N packets (default {DEFAULT_MAX_PACKETS}); marked as reached in output",
    )
    parser.add_argument(
        "--max-seconds",
        type=float,
        default=DEFAULT_MAX_SECONDS,
        help=f"soft wall-clock limit in seconds (default {DEFAULT_MAX_SECONDS:g}); partial output is kept",
    )
    parser.add_argument(
        "--top",
        type=int,
        default=DEFAULT_TOP,
        help=f"number of conversations/streams to list (default {DEFAULT_TOP})",
    )
    parser.add_argument(
        "--max-output-bytes",
        type=int,
        default=DEFAULT_MAX_OUTPUT_BYTES,
        help=f"bound script output in bytes (default {DEFAULT_MAX_OUTPUT_BYTES})",
    )
    parser.add_argument("--version", action="version", version=f"pcap_triage {VERSION}")
    args = parser.parse_args(argv)
    if args.max_packets < 1:
        parser.error("--max-packets 必须 >= 1")
    if not (args.max_seconds > 0):
        parser.error("--max-seconds 必须 > 0")
    if args.top < 1:
        parser.error("--top 必须 >= 1")
    if args.max_output_bytes < 1024 or args.max_output_bytes > 1024 * 1024:
        parser.error("--max-output-bytes 必须在 1024 到 1048576 之间")
    return args


def run(args: argparse.Namespace) -> str:
    display_path = args.file
    real_path, file_size = check_input_file(args.file)
    fmt = probe_format(real_path)
    meta: dict[str, Any] = {}
    stats = Stats(
        mode=args.mode,
        top=args.top,
        max_packets=args.max_packets,
        max_seconds=args.max_seconds,
    )
    started = time.monotonic()
    frames = iter_frames(real_path, fmt, meta)
    try:
        for ts, frame, _wirelen, linktype in frames:
            if stats.packets >= args.max_packets:
                stats.reached.add("max_packets")
                break
            stats.add_packet(ts, frame, linktype)
            if time.monotonic() - started > args.max_seconds:
                stats.reached.add("max_seconds")
                break
    finally:
        close = getattr(frames, "close", None)
        if callable(close):
            close()
    if stats.packets and time.monotonic() - started > args.max_seconds and not stats.reached:
        # The soft limit was crossed on the last batch of packets.
        stats.reached.add("max_seconds")
    text = render(stats, meta, display_path=display_path, file_size=file_size)
    return bound_output(text, args.max_output_bytes)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        text = run(args)
    except ToolError as exc:
        print(f"pcap_triage: error: {exc}", file=sys.stderr)
        return 2
    except BrokenPipeError:
        return 0
    except KeyboardInterrupt:
        print("pcap_triage: interrupted", file=sys.stderr)
        return 130
    except Exception as exc:  # defensive: keep errors clear, no traceback noise
        print(f"pcap_triage: error: 解析失败（{type(exc).__name__}）：{exc}", file=sys.stderr)
        return 2
    try:
        sys.stdout.write(text)
        if not text.endswith("\n"):
            sys.stdout.write("\n")
        sys.stdout.flush()
    except BrokenPipeError:
        return 0
    return 0


if __name__ == "__main__":
    sys.exit(main())
