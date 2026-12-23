"""Local two-speaker separation. Only the selected WAV goes to stdout."""
import json
import sys
import wave
from pathlib import Path

import numpy as np
import onnxruntime as ort
import sherpa_onnx as so

RATE = 16000
SIZE = RATE * 4


def unit(x):
    return x / max(np.linalg.norm(x), 1e-10)


def rms(x):
    return np.sqrt(np.mean(x * x))


def separator(root):
    # The Rust launcher prepends the pinned MLX backend on Apple Silicon.
    backend = globals().get("GPU")
    if backend is not None:
        model = backend(root / "mossformer.onnx")
        return model.run
    options = ort.SessionOptions()
    options.intra_op_num_threads = 6
    model = ort.InferenceSession(str(root / "mossformer.onnx"), options,
                                 providers=["CPUExecutionProvider"])

    return lambda x: model.run(None, {"mix": x})[0]


def separate(audio, root):
    reference = unit(np.array(json.loads((root / "campplus-v1.json").read_text())))
    extractor = so.SpeakerEmbeddingExtractor(
        so.SpeakerEmbeddingExtractorConfig(model=str(root / "campplus.onnx"))
    )
    infer = separator(root)

    def score(x):
        stream = extractor.create_stream()
        stream.accept_waveform(RATE, x)
        stream.input_finished()
        return reference @ unit(np.array(extractor.compute(stream)))

    out = np.zeros_like(audio)
    weight = np.zeros_like(audio)
    last = max(0, len(audio) - SIZE)
    matched = False
    for i in [*range(0, last, RATE * 3), last]:
        x = audio[i:i + SIZE]
        power = rms(x)
        if power < 1e-5:
            continue
        normalized = np.pad(x * .05 / power, (0, SIZE - len(x)))
        tracks = infer(normalized[None].astype("f"))[:, :len(x)]
        levels = np.array([rms(z) for z in tracks])
        if not np.isfinite(levels).all() or max(levels) < 1e-6:
            continue
        tracks = tracks * (power / np.maximum(levels, 1e-7))[:, None]
        scores = [score(z) if level > max(levels) * .05 else -1
                  for z, level in zip(tracks, levels)]
        best = int(np.argmax(scores))
        # The order can flip on each window. Mute ambiguous or absent speakers.
        if not (scores[best] >= .35 and scores[best] - scores[1-best] >= .1):
            continue
        matched = True
        window = np.hanning(len(x))
        out[i:i + SIZE] += tracks[best] * unit(levels)[best] * window
        weight[i:i + SIZE] += window
    if not matched:
        sys.exit(3)
    return out / np.maximum(weight, 1e-6)


if __name__ == "__main__":
    with wave.open(sys.argv[1], "rb") as src:
        if (src.getnchannels(), src.getsampwidth(), src.getframerate()) != (1, 2, RATE):
            sys.exit(4)
        samples = np.frombuffer(src.readframes(src.getnframes()), "<i2").astype("f") / 32768
    if len(samples) < RATE:
        sys.exit(4)
    clean = separate(samples, Path(sys.argv[2]))
    with wave.open(sys.stdout.buffer, "wb") as dst:
        dst.setparams((1, 2, RATE, len(clean), "NONE", ""))
        dst.writeframes(np.clip(np.rint(clean * 32768), -32768, 32767).astype("<i2").tobytes())
