#!/usr/bin/env python3
"""Generate small fixture PDFs for manual/interoperability checks.

Usage:
    python tools/fixtures/generate_fixtures.py [OUTPUT_DIR]

Writes two files into OUTPUT_DIR (default: ./fixtures-out):

    basic.pdf             Two-page unencrypted document.
    encrypted-rc4.pdf     Same structure protected with the PDF
                          standard security handler, V=2 / R=3,
                          RC4-128 (spec Algorithms 2, 3 and 5).

The encrypted fixture uses these fixture passwords (test-only
credentials for generated samples, never real secrets):

    user password:   user-secret-value
    owner password:  owner-secret-value

The encryption here is implemented from the PDF specification with
only the Python standard library (hashlib), independently of the
Rust writer used by the crate tests, so opening the generated file
with the engine is a genuine cross-implementation check. Generated
files are meant for scratch directories and are not committed.

Examples:
    python tools/fixtures/generate_fixtures.py /tmp/pdf-fixtures
    cargo run -p mpdfu-engine --example inspect -- \\
        /tmp/pdf-fixtures/encrypted-rc4.pdf --password user-secret-value
"""

import hashlib
import os
import struct
import sys

USER_PASSWORD = "user-secret-value"
OWNER_PASSWORD = "owner-secret-value"
FILE_ID = b"fixture-rc4-id-001"

# Spec Algorithm 2 padding string used to pad/truncate passwords.
PADDING = bytes.fromhex(
    "28bf4e5e4e758a4164004e56fffa01082e2e00b6d0683e802f0ca9fe6453697a"
)

PERMISSIONS = -3904
KEY_LENGTH_BYTES = 16  # 128-bit RC4


def pad_password(password: bytes) -> bytes:
    return password[:32] + PADDING[: 32 - min(len(password), 32)]


def rc4(key: bytes, data: bytes) -> bytes:
    """RC4 stream cipher (spec Algorithm 1 primitive)."""
    state = list(range(256))
    j = 0
    for i in range(256):
        j = (j + state[i] + key[i % len(key)]) % 256
        state[i], state[j] = state[j], state[i]
    out = bytearray()
    i = j = 0
    for byte in data:
        i = (i + 1) % 256
        j = (j + state[i]) % 256
        state[i], state[j] = state[j], state[i]
        out.append(byte ^ state[(state[i] + state[j]) % 256])
    return bytes(out)


def owner_value() -> bytes:
    """Spec Algorithm 3 for revision 3: derive /O from both passwords."""
    digest = hashlib.md5(pad_password(OWNER_PASSWORD.encode())).digest()
    for _ in range(50):
        digest = hashlib.md5(digest[:KEY_LENGTH_BYTES]).digest()
    owner_key = digest[:KEY_LENGTH_BYTES]
    data = pad_password(USER_PASSWORD.encode())
    for round_no in range(20):
        round_key = bytes(b ^ round_no for b in owner_key)
        data = rc4(round_key, data)
    return data


def file_key_and_user_value(owner: bytes):
    """Spec Algorithms 2 and 5 for revision 3: file key and /U."""
    digest = hashlib.md5(
        pad_password(USER_PASSWORD.encode())
        + owner
        + struct.pack("<i", PERMISSIONS)
        + FILE_ID
    ).digest()
    for _ in range(50):
        digest = hashlib.md5(digest[:KEY_LENGTH_BYTES]).digest()
    key = digest[:KEY_LENGTH_BYTES]
    data = rc4(key, hashlib.md5(PADDING + FILE_ID).digest())
    for round_no in range(1, 20):
        round_key = bytes(b ^ round_no for b in key)
        data = rc4(round_key, data)
    user_value = data + bytes(range(16))
    return key, user_value


def object_key(file_key: bytes, obj_num: int, gen_num: int = 0) -> bytes:
    material = file_key + obj_num.to_bytes(3, "little") + gen_num.to_bytes(2, "little")
    digest = hashlib.md5(material).digest()
    return digest[: min(len(file_key) + 5, 16)]


def hex_string(data: bytes) -> bytes:
    return b"<" + data.hex().encode() + b">"


def stream_object(body: bytes) -> bytes:
    return (
        b"<< /Length "
        + str(len(body)).encode()
        + b" >>\nstream\n"
        + body
        + b"\nendstream"
    )


def assemble(objects, root_id: int, info_id: int, trailer_extra: bytes) -> bytes:
    """Assemble object bodies (1-based order) into a PDF byte string."""
    out = bytearray(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for number, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += (
            str(number).encode()
            + b" 0 obj\n"
            + body
            + b"\nendobj\n"
        )
    xref_start = len(out)
    size = len(objects) + 1
    out += f"xref\n0 {size}\n0000000000 65535 f \n".encode()
    for offset in offsets:
        out += f"{offset:010} 00000 n \n".encode()
    out += b"trailer\n<< /Size " + str(size).encode()
    out += b" /Root " + str(root_id).encode() + b" 0 R"
    out += b" /Info " + str(info_id).encode() + b" 0 R"
    out += trailer_extra
    out += (
        b" >>\nstartxref\n" + str(xref_start).encode() + b"\n%%EOF\n"
    )
    return bytes(out)


PAGE_ONE_CONTENT = (
    b"0 0 1 rg 100 100 200 80 re f\n0 g\n"
    b"BT /F1 24 Tf 100 700 Td (Fixture page one) Tj ET\n"
)
PAGE_TWO_CONTENT = (
    b"0 1 0 rg 100 100 200 80 re f\n0 g\n"
    b"BT /F1 24 Tf 100 700 Td (Fixture page two) Tj ET\n"
)


def plain_objects():
    return [
        b"<< /Title (Fixture Document) /Author (Fixture Author) "
        b"/Creator (tools/fixtures generator) >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>",
        b"<< /Type /Pages /Kids [4 0 R 5 0 R] /Count 2 "
        b"/MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 2 0 R >> >> >>",
        b"<< /Type /Page /Parent 3 0 R /Contents 6 0 R >>",
        b"<< /Type /Page /Parent 3 0 R /Contents 7 0 R >>",
        stream_object(PAGE_ONE_CONTENT),
        stream_object(PAGE_TWO_CONTENT),
        b"<< /Type /Catalog /Pages 3 0 R >>",
    ]


def encrypted_objects():
    owner = owner_value()
    key, user_value = file_key_and_user_value(owner)

    def enc_string(obj_num: int, text: bytes) -> bytes:
        return hex_string(rc4(object_key(key, obj_num), text))

    def enc_stream(obj_num: int, body: bytes) -> bytes:
        return stream_object(rc4(object_key(key, obj_num), body))

    encrypt_dict = (
        b"<< /Filter /Standard /V 2 /R 3 /Length 128 /P "
        + str(PERMISSIONS).encode()
        + b" /O "
        + hex_string(owner)
        + b" /U "
        + hex_string(user_value)
        + b" >>"
    )
    objects = [
        b"<< /Title "
        + enc_string(1, b"Fixture Document")
        + b" /Author "
        + enc_string(1, b"Fixture Author")
        + b" /Creator "
        + enc_string(1, b"tools/fixtures generator")
        + b" >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>",
        b"<< /Type /Pages /Kids [4 0 R 5 0 R] /Count 2 "
        b"/MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 2 0 R >> >> >>",
        b"<< /Type /Page /Parent 3 0 R /Contents 6 0 R >>",
        b"<< /Type /Page /Parent 3 0 R /Contents 7 0 R >>",
        enc_stream(6, PAGE_ONE_CONTENT),
        enc_stream(7, PAGE_TWO_CONTENT),
        b"<< /Type /Catalog /Pages 3 0 R >>",
        encrypt_dict,
    ]
    return objects


def main(argv) -> int:
    out_dir = argv[1] if len(argv) > 1 else "fixtures-out"
    os.makedirs(out_dir, exist_ok=True)
    trailer_id = b" /ID [" + hex_string(FILE_ID) + b" " + hex_string(FILE_ID) + b"]"

    plain = assemble(plain_objects(), root_id=8, info_id=1, trailer_extra=trailer_id)
    plain_path = os.path.join(out_dir, "basic.pdf")
    with open(plain_path, "wb") as handle:
        handle.write(plain)

    encrypted = encrypted_objects()
    trailer_enc = trailer_id + b" /Encrypt 9 0 R"
    encrypted_bytes = assemble(
        encrypted, root_id=8, info_id=1, trailer_extra=trailer_enc
    )
    encrypted_path = os.path.join(out_dir, "encrypted-rc4.pdf")
    with open(encrypted_path, "wb") as handle:
        handle.write(encrypted_bytes)

    print(f"wrote {plain_path} ({len(plain)} bytes)")
    print(f"wrote {encrypted_path} ({len(encrypted_bytes)} bytes)")
    print(f"user password:   {USER_PASSWORD}")
    print(f"owner password:  {OWNER_PASSWORD}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
