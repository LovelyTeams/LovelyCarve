"""Independent XTS-AES vectors for the vendored xts-mode.

Produced with Python `cryptography` (OpenSSL); no Rust code writes these bytes.
Each line holds a key (32 bytes for XTS-AES-128, 64 for XTS-AES-256), the
16-byte data-unit tweak before it is encrypted with the second key half, the
data-unit length and the ciphertext, in hex. The plaintext of every case is
`(i * 7 + 3) mod 256` for byte `i`. Lengths that are not a multiple of 16
exercise ciphertext stealing.

Run from this directory: python generate_vectors.py > vectors.txt
"""
import hashlib

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

LENGTHS = [16, 17, 31, 32, 33, 47, 48, 100, 512, 527, 4096]
TWEAKS = [0, 1, 0x1_0000_0005, (1 << 64) + 7, (1 << 127) | 0x55]


def key(size, label):
    material = b""
    counter = 0
    while len(material) < size:
        material += hashlib.sha256(f"{label}-{counter}".encode()).digest()
        counter += 1
    return material[:size]


for key_size in (32, 64):
    for index, length in enumerate(LENGTHS):
        material = key(key_size, f"xts-{key_size}-{length}")
        tweak = TWEAKS[index % len(TWEAKS)].to_bytes(16, "little")
        plain = bytes((i * 7 + 3) & 0xFF for i in range(length))
        encryptor = Cipher(algorithms.AES(material), modes.XTS(tweak)).encryptor()
        ciphertext = encryptor.update(plain) + encryptor.finalize()
        print(material.hex(), tweak.hex(), length, ciphertext.hex())
