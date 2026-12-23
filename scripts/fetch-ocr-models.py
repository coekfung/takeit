#!/usr/bin/env python3
"""Download and SHA256-verify RapidOCR PP-OCRv5 mobile ONNX models."""

import hashlib
import http.client
import os
import shutil
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENSE_SRC = ROOT / "packaging" / "ocr" / "THIRD_PARTY_LICENSES.txt"

MODELS = [
    (
        "det.onnx",
        "4d97c44a20d30a81aad087d6a396b08f786c4635742afc391f6621f5c6ae78ae",
        [
            "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/det/ch_PP-OCRv5_det_mobile.onnx",
            "https://huggingface.co/ogkalu/ppocr-v5-onnx/resolve/main/ch_PP-OCRv5_mobile_det.onnx",
        ],
    ),
    (
        "rec.onnx",
        "5825fc7ebf84ae7a412be049820b4d86d77620f204a041697b0494669b1742c5",
        [
            "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile.onnx",
            "https://huggingface.co/ogkalu/ppocr-v5-onnx/resolve/main/ch_PP-OCRv5_rec_mobile_infer.onnx",
        ],
    ),
]


def default_dest() -> Path:
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "takeit" / "models"
    if sys.platform == "win32":
        base = os.environ.get("LOCALAPPDATA") or str(Path.home() / "AppData" / "Local")
        return Path(base) / "takeit" / "models"
    raise SystemExit(f"unsupported platform: {sys.platform}")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def fetch_one(dest: Path, filename: str, expected_sha256: str, urls: list[str]) -> None:
    target = dest / filename
    if target.is_file() and sha256_file(target) == expected_sha256:
        print(f"ok (cached): {target}")
        return

    tmp = target.with_suffix(target.suffix + ".tmp")
    errors = []
    for url in urls:
        try:
            print(f"downloading {filename} from {url} ...")
            req = urllib.request.Request(
                url, headers={"User-Agent": "takeit-fetch-ocr-models"}
            )
            h = hashlib.sha256()
            with (
                urllib.request.urlopen(req, timeout=120) as resp,
                tmp.open("wb") as out,
            ):
                for chunk in iter(lambda: resp.read(1 << 20), b""):
                    h.update(chunk)
                    out.write(chunk)
            actual = h.hexdigest()
            if actual != expected_sha256:
                tmp.unlink(missing_ok=True)
                errors.append(
                    f"{url}: sha256 mismatch (got {actual}, expected {expected_sha256})"
                )
                continue
            tmp.replace(target)
            print(f"ok: {target}")
            return
        except (OSError, http.client.HTTPException) as err:
            tmp.unlink(missing_ok=True)
            errors.append(f"{url}: {err}")

    raise SystemExit(f"failed to download {filename}:\n  " + "\n  ".join(errors))


def main() -> None:
    if len(sys.argv) > 2:
        raise SystemExit(f"usage: {sys.argv[0]} [dest_dir]")
    if not LICENSE_SRC.is_file():
        raise SystemExit(f"missing required license file: {LICENSE_SRC}")
    dest = Path(sys.argv[1]) if len(sys.argv) == 2 else default_dest()
    dest.mkdir(parents=True, exist_ok=True)

    for filename, expected_sha256, urls in MODELS:
        fetch_one(dest, filename, expected_sha256, urls)

    shutil.copy2(LICENSE_SRC, dest / LICENSE_SRC.name)


if __name__ == "__main__":
    main()
