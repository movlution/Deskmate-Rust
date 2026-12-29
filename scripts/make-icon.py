# Regenerate the Windows executable and package icons with Pillow.
#   python scripts/make-icon.py
import os

from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]


def artwork():
    image = Image.open(os.path.join(ROOT, "res", "deskmate.png")).convert("RGBA")
    # Suppress faint glow outside the ribbon before fitting it to small icons.
    alpha = image.getchannel("A").point(lambda a: max(0, (a - 80) * 255 / 175))
    image.putalpha(alpha)
    return image.crop(alpha.getbbox())


MARK = artwork()


def draw(size):
    icon = Image.new("RGBA", (size, size))
    height = size if size < 24 else size - 2 * round(size * 0.04)
    width = 2 * round(height * MARK.width / (2 * MARK.height))
    mark = MARK.resize((width, height), Image.Resampling.LANCZOS)
    icon.paste(mark, ((size - width) // 2, (size - height) // 2))
    return icon


def main():
    frames = [draw(s) for s in ICO_SIZES]
    big = frames[-1]
    big.save(os.path.join(ROOT, "res", "deskmate.ico"), sizes=[(s, s) for s in ICO_SIZES], append_images=frames[:-1])
    assets = os.path.join(ROOT, "package", "content", "Assets")
    draw(150).save(os.path.join(assets, "logo.png"))
    draw(256).save(os.path.join(assets, "logo44.png"))
    store()
    print("icon written:", ICO_SIZES)


def store():
    """The Microsoft Store package's logos, each at the sizes Windows asks for."""
    to = os.path.join(ROOT, "package", "store", "Assets")
    os.makedirs(to, exist_ok=True)
    for name, size in [("StoreLogo", 50), ("Square44x44Logo", 44), ("Square150x150Logo", 150)]:
        for scale in (100, 200):
            draw(size * scale // 100).save(os.path.join(to, f"{name}.scale-{scale}.png"))
    for size in (16, 20, 24, 32, 40, 48, 64, 256):
        for kind in ("", "_altform-unplated", "_altform-lightunplated"):
            draw(size).save(os.path.join(to, f"Square44x44Logo.targetsize-{size}{kind}.png"))


if __name__ == "__main__":
    main()
