"""MLX execution for the pinned MossFormer2 SS 16K graph only.

The encoder has stride 8 and a 16-sample kernel. Keep the export's 193
padding frames per final attention block, slicing positions and scaling
normalization for shorter windows. No model weights are modified on disk.
"""

import hashlib
import sys

import mlx.core as mx
import numpy as np
import onnx


class GPU:
    def __init__(self, path, groups=32, dtype=mx.float32):
        self.dtype = dtype
        if not 1 <= groups <= 32:
            raise ValueError("unsupported attention length")
        with open(path, "rb") as f:
            if (
                hashlib.file_digest(f, "sha256").hexdigest()
                != "54f956bd96736b6f8713d6d31599c31f12cfe591875768088cbe893193f7f1b6"
            ):
                raise ValueError("unexpected separation model")
        mx.set_cache_limit(256 * 1024**2)
        m = onnx.load(str(path), load_external_data=False).graph
        v = {a.name: onnx.numpy_helper.to_array(a) for a in m.initializer}
        self.ops = []
        for n in m.node:
            if n.op_type == "Constant":
                v[n.output[0]] = onnx.numpy_helper.to_array(n.attribute[0].t)
                continue
            self.ops.append(
                (
                    n.op_type,
                    list(n.input),
                    list(n.output),
                    {a.name: onnx.helper.get_attribute_value(a) for a in n.attribute},
                )
            )
        self.size = groups * 256 * 8 - 1536
        self.v = {"": None}
        for k, a in v.items():
            if 7999 in a.shape:
                a = a.take(range(self.size // 8 - 1), axis=a.shape.index(7999))
            if a.size < 10:
                for old, new in [
                    (64000, self.size),
                    (8192, groups * 256),
                    (7999, self.size // 8 - 1),
                ]:
                    a = np.where(a == old, new, a)
                if a.ndim == 1 and a.size == 4 and a[1] == 32:
                    a[1] = groups
            self.v[k] = (
                mx.array(a.astype("f"), dtype=dtype) if a.dtype.kind == "f" else a.tolist()
            )
        self.out = m.output[0].name

    def forward(self, x):
        v = self.v.copy()
        v["mix"] = x
        for op, ins, outs, a in self.ops:
            u, *args = [v[k] for k in ins]
            b = args[0] if args else None
            if op == "Add":
                z = u + b
            elif op == "Sub":
                z = u - b
            elif op == "Mul":
                z = u * b
            elif op == "Div":
                z = u / b
            elif op == "MatMul":
                z = u @ b
            elif op == "Gemm":
                z = mx.addmm(args[1], u, b)
            elif op == "Reshape":
                z = mx.reshape(u, b)
            elif op == "Transpose":
                z = mx.transpose(u, a["perm"])
            elif op == "Slice":
                idx = [slice(None)] * u.ndim
                for d, l, h in zip(args[2], b, args[1]):
                    idx[d] = slice(l, h if h < 2**31 else None)
                z = u[tuple(idx)]
            elif op == "Concat":
                z = mx.concatenate([u] + args, axis=a["axis"])
            elif op == "ReduceMean":
                z = mx.mean(u, axis=a["axes"], keepdims=True)
            elif op == "ReduceSum":
                z = mx.sum(u, axis=b, keepdims=True)
            elif op == "Relu":
                z = mx.maximum(u, 0)
            elif op == "Sqrt":
                z = mx.sqrt(u)
            elif op == "Pow":
                z = u**b
            elif op == "Sigmoid":
                z = mx.sigmoid(u)
            elif op == "Tanh":
                z = mx.tanh(u)
            elif op == "Neg":
                z = -u
            elif op == "LayerNormalization":
                z = mx.fast.layer_norm(u, b, args[1], a["epsilon"])
            elif op == "Clip":
                z = mx.maximum(u, b)
            elif op == "Gather":
                z = mx.take(u, b, axis=a["axis"])
            elif op == "Split":
                v.update(zip(outs, mx.split(u, len(outs), axis=a["axis"])))
                continue
            elif op == "Squeeze":
                z = mx.squeeze(u, axis=b)
            elif op == "Unsqueeze":
                z = mx.expand_dims(u, axis=b)
            elif op == "Pad":
                z = mx.pad(u, list(zip(b[: u.ndim], b[u.ndim :])))
            elif op == "Conv":
                z = mx.conv1d(
                    u.swapaxes(1, 2),
                    b.swapaxes(1, 2),
                    stride=a["strides"][0],
                    padding=a["pads"][0],
                    groups=a["group"],
                    dilation=a["dilations"][0],
                )
                if len(args) > 1:
                    z = z + args[1]
                z = z.swapaxes(1, 2)
            elif op == "ConvTranspose":
                z = mx.conv_transpose1d(
                    u.swapaxes(1, 2), b.transpose(1, 2, 0), stride=8
                ).swapaxes(1, 2)
            else:
                raise ValueError(op)
            v[outs[0]] = z
        return v[self.out]

    def run(self, x):
        return np.array(self.forward(mx.array(x, dtype=self.dtype)).astype(mx.float32))


def serve(path):
    # Only the short-lived online candidates use bfloat16. Its exponent
    # range covers attention activations which overflow float16. Offline
    # history extraction continues to use the full precision graph.
    model = GPU(path, 13, mx.bfloat16)
    model.run(np.zeros((1, model.size), dtype="f"))
    sys.stdout.buffer.write(b"OK")
    sys.stdout.buffer.flush()
    while True:
        buf = sys.stdin.buffer.read(model.size * 2)
        if len(buf) != model.size * 2:
            return
        x = np.frombuffer(buf, dtype="<i2").astype("f")
        scaled = x * (0.05 / max(np.sqrt(np.mean(x * x)), 1e-6))
        tracks = model.run(scaled[None])
        if tracks.shape != (2, model.size) or not np.isfinite(tracks).all():
            raise ValueError("invalid separation result")
        levels = np.sqrt(np.mean(tracks**2, axis=1))
        for level, track in zip(levels, tracks):
            if level <= max(1e-6, max(levels) * 0.05):
                track = np.zeros_like(track)
            else:
                track = track * (1300 / level)
            sys.stdout.buffer.write(
                np.clip(track, -32768, 32767).astype("<i2").tobytes()
            )
        sys.stdout.buffer.flush()
