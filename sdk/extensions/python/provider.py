"""Version 1 batch-transform adapter for a confined Python runtime.

Only declared selection fields cross the process boundary. The native
container, rather than Python-level introspection restrictions, owns OS
resource isolation and termination.
"""
import contextlib
import io
import json
import math
import struct
import sys
import traceback

MAX_TEXT = 4096
MAX_SOURCE = 64 * 1024
FIELDS = (
    ("position", 1, 0, 2),
    ("scale", 2, 2, 2),
    ("anchor", 4, 4, 2),
    ("rotation_degrees", 8, 6, 1),
    ("opacity", 16, 7, 1),
)
TIMES = (("timeline_start", 32), ("timeline_end", 64), ("duration", 128))


class Capture(io.TextIOBase):
    def __init__(self):
        self.buffered = bytearray()

    def write(self, text):
        # At most the remaining UTF-8 capacity is ever encoded.
        room = MAX_TEXT - len(self.buffered)
        if room:
            data = text[:room].encode("utf-8", "replace")[:room]
            self.buffered.extend(data.decode("utf-8", "ignore").encode("utf-8"))
        return len(text)

    def value(self):
        return self.buffered.decode("utf-8")


def read_exact(stream, length):
    data = stream.read(length)
    if len(data) != length:
        raise ValueError("incomplete provider request")
    return data


def read_request(stream):
    magic, count, reads, writes, kind, length = struct.unpack("<4s4BI", read_exact(stream, 12))
    if magic != b"MXB1" or not 1 <= count <= 32 or not reads or not 1 <= writes <= 31:
        raise ValueError("invalid batch shape")
    if kind != 1 or not 1 <= length <= MAX_SOURCE:
        raise ValueError("invalid script request")
    visual = read_exact(stream, count * 32)
    selection = []
    for lanes in struct.iter_unpack("<8f", visual):
        row = {}
        for name, mask, offset, size in FIELDS:
            values = lanes[offset:offset + size]
            if reads & mask:
                if not all(math.isfinite(v) for v in values):
                    raise ValueError("invalid input")
                row[name] = values[0] if size == 1 else list(values)
            elif any(struct.pack("<f", v) != b"\0" * 4 for v in values):
                raise ValueError("undeclared input lane")
        selection.append(row)
    if reads & 224:
        for row, words in zip(selection, struct.iter_unpack("<6q", read_exact(stream, count * 48))):
            for index, (name, mask) in enumerate(TIMES):
                n, d = words[index * 2:index * 2 + 2]
                if reads & mask:
                    if d <= 0:
                        raise ValueError("invalid exact time")
                    row[name] = {"numerator": str(n), "denominator": str(d)}
                elif n or d:
                    raise ValueError("undeclared time")
    source = read_exact(stream, length).decode("utf-8")
    if stream.read(1) or not source.strip() or "\0" in source:
        raise ValueError("invalid script frame")
    return selection, writes, source


def checked_float(value):
    if type(value) not in (int, float) or not math.isfinite(value):
        raise ValueError("expected a finite transform value")
    number = struct.unpack("<f", struct.pack("<f", value))[0]
    if not math.isfinite(number):
        raise ValueError("transform exceeds f32 range")
    return number


def proposals(result, count, writes):
    if not isinstance(result, (list, tuple)) or len(result) != count:
        raise ValueError("return one write object per selected clip")
    expected = {name for name, mask, _, _ in FIELDS if writes & mask}
    values = []
    for proposal in result:
        if type(proposal) is not dict or proposal.keys() != expected:
            raise ValueError("write fields differ from the approved command")
        lanes = [0.0] * 8
        for name, mask, offset, size in FIELDS:
            if not writes & mask:
                continue
            value = proposal[name]
            if size == 1:
                lanes[offset] = checked_float(value)
            else:
                if not isinstance(value, (list, tuple)) or len(value) != size:
                    raise ValueError("expected two transform components")
                lanes[offset:offset + size] = [checked_float(component) for component in value]
        values.extend(lanes)
    return values


def execute(selection, writes, source):
    capture = Capture()
    try:
        with contextlib.redirect_stdout(capture), contextlib.redirect_stderr(capture):
            scope = {"__name__": "__mondrian_guest__"}
            exec(compile(source, "extension.py", "exec"), scope)
            function = scope.get("transform")
            if not callable(function):
                raise ValueError("define transform(clips)")
            result = proposals(function(selection), len(selection), writes)
        return {"status": "completed", "values": result, "output": capture.value()}
    except BaseException as error:
        diagnostic = Capture()
        traceback.print_exception(type(error), error, error.__traceback__, limit=-8, file=diagnostic)
        return {"status": "rejected", "diagnostic": diagnostic.value() or "Python rejected the script",
                "output": capture.value()}


def main():
    protocol = sys.stdout.buffer
    protocol.write(b"MXP1\x0fbatch-transform")
    protocol.flush()
    selection, writes, source = read_request(sys.stdin.buffer)
    reply = execute(selection, writes, source)
    protocol.write(json.dumps(reply, ensure_ascii=False, allow_nan=False,
                              separators=(",", ":")).encode("utf-8"))
    protocol.flush()


if __name__ == "__main__":
    main()
