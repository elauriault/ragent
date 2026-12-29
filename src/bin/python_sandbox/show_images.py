"""Prints the images that a program saved to show them, in a size that suits the model."""

import base64
import glob
import io

from PIL import Image, ImageOps

MAX_IMAGES = 4
# The model sees no more detail than this, and larger images take much longer to send.
MAX_SIDE = 2048
MAX_PNG_BYTES = 1_000_000


def encode(path):
    with Image.open(path) as image:
        image = ImageOps.exif_transpose(image).convert("RGBA")
    image.thumbnail((MAX_SIDE, MAX_SIDE))
    # Otherwise black text on a transparent background would be invisible.
    page = Image.new("RGBA", image.size, "white")
    page.alpha_composite(image)
    page = page.convert("RGB")
    data = io.BytesIO()
    page.save(data, "PNG")
    if data.tell() <= MAX_PNG_BYTES:
        return "image/png", data.getvalue()
    data = io.BytesIO()
    page.save(data, "JPEG", quality=90)
    return "image/jpeg", data.getvalue()


paths = sorted(glob.glob("/tmp/show*"))
for path in paths[:MAX_IMAGES]:
    try:
        kind, data = encode(path)
        print(f"image:{kind}:{base64.b64encode(data).decode()}")
    except Exception as error:
        print(f"problem:cannot show {path!r}: {error!r}")
if len(paths) > MAX_IMAGES:
    print(f"problem:only the first {MAX_IMAGES} images are shown, by name")
