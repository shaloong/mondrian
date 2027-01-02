"""Pack one pinned YuNet export for Mondrian's offline CPU and device kernels.

Only needed to reproduce the bundled weights. Does not download or execute a
model. Reject other protobufs before parsing the known ONNX tensor subset.
"""

import hashlib
import math
from pathlib import Path
import struct
import sys

SOURCE = "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4"


def fields(data):
    position = 0

    def varint():
        nonlocal position
        result = shift = 0
        while True:
            byte = data[position]
            position += 1
            result |= (byte & 127) << shift
            if byte < 128:
                return result
            shift += 7

    result = {}
    while position < len(data):
        tag = varint()
        wire = tag & 7
        if wire == 0:
            value = varint()
        else:
            length = varint() if wire == 2 else {1: 8, 5: 4}[wire]
            value = data[position : position + length]
            position += length
        result.setdefault(tag >> 3, []).append(value)
    return result


def pack(path):
    source = path.read_bytes()
    if hashlib.sha256(source).hexdigest() != SOURCE:
        raise ValueError("expected the pinned March 2023 YuNet model")
    graph = fields(fields(source)[7][0])
    tensors = {item[8][0]: item for item in map(fields, graph[5])}
    nodes = list(map(fields, graph[1]))
    output = bytearray()

    def tensor(name):
        dims = tensors[name][1]
        return dims, struct.unpack(f"<{math.prod(dims)}f", tensors[name][9][0])

    def append(*indices):
        # Concatenate classification, objectness and box regression into one
        # eight-lane head. Neither landmarks nor their weights are used.
        biases = []
        filters = []
        for index in indices:
            _, kernel, bias = nodes[index][1]
            (channels, inputs, h, w), values = tensor(kernel)
            biases.extend(tensor(bias)[1])
            step = inputs * h * w
            filters.extend(values[i : i + step] for i in range(0, len(values), step))
        padding = (-len(biases)) % 4
        values = biases + [0.] * padding
        for y in range(h):
            for x in range(w):
                for c in range(inputs if inputs != 3 else 4):
                    values.extend(f[(c * h + y) * w + x] if c < inputs else 0. for f in filters)
                    values.extend([0.] * padding)
        output.extend(struct.pack(f"<{len(values)}f", *values))

    for index, node in enumerate(nodes[:52]):
        if node[4] == [b"Conv"]:
            append(index)
    for stride_index in range(3):
        for layer in range(2):
            append(*(base + 2 * stride_index + layer for base in (52, 64, 58)))
    return output


if __name__ == "__main__":
    weights = pack(Path(sys.argv[1]))
    Path(__file__).with_name("2023mar.f32le").write_bytes(weights)
    print(len(weights), hashlib.sha256(weights).hexdigest())
