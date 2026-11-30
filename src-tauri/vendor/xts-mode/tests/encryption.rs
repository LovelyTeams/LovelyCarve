use aes::{cipher::generic_array::GenericArray, Aes128, Aes256};
use cipher::{BlockCipher, BlockDecrypt, BlockEncrypt, KeyInit};
use rand::Rng;
use xts_mode::{get_tweak_default, Xts128};

fn make_xts_aes_128(key: &[u8]) -> Xts128<Aes128> {
    let cipher_1 = Aes128::new(GenericArray::from_slice(&key[..16]));
    let cipher_2 = Aes128::new(GenericArray::from_slice(&key[16..]));

    Xts128::<Aes128>::new(cipher_1, cipher_2)
}

fn make_xts_aes_256(key: &[u8]) -> Xts128<Aes256> {
    let cipher_1 = Aes256::new(GenericArray::from_slice(&key[..32]));
    let cipher_2 = Aes256::new(GenericArray::from_slice(&key[32..]));

    Xts128::<Aes256>::new(cipher_1, cipher_2)
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut key = vec![0; len];
    rand::thread_rng().try_fill(&mut key[..]).unwrap();
    key
}

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn recrypt_128() {
    let plaintext = b"Yu9b5QgBck wBogw5ATwAHLEV YWDPK2mS";
    assert_eq!(plaintext.len(), 34);
    let mut buffer = plaintext.to_owned();

    let xts = make_xts_aes_128(&hex(
        "000102030405060708090a0b0c0d0e0f000102030405060708090a0b0c0d0e0f",
    ));

    let tweak = get_tweak_default(0);
    xts.encrypt_sector(&mut buffer, tweak);
    let _encrypted = buffer;
    xts.decrypt_sector(&mut buffer, tweak);

    assert_eq!(&buffer[..], &plaintext[..]);
}

#[test]
fn recrypt_no_remainder_128() {
    let plaintext = b"ATwAHLEVk WDPK2m5D1ZY9QpLyW 3aK9";
    assert_eq!(plaintext.len(), 32);
    let mut buffer = plaintext.to_owned();

    let xts = make_xts_aes_128(&hex(
        "000102030405060708090a0b0c0d0e0f000102030405060708090a0b0c0d0e0f",
    ));

    let tweak = get_tweak_default(0);
    xts.encrypt_sector(&mut buffer, tweak);
    let _encrypted = buffer;
    xts.decrypt_sector(&mut buffer, tweak);

    assert_eq!(&buffer[..], &plaintext[..]);
}

#[test]
fn recrypt_256() {
    let plaintext = b"Yu9b5QgBck wBogw5ATwAHLEV YWDPK2mS";
    assert_eq!(plaintext.len(), 34);
    let mut buffer = plaintext.to_owned();

    let xts = make_xts_aes_256(&hex(
        "000102030405060708090a0b0c0d0e0f000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f101112131415161718191a1b1c1d1e1f",
    ));

    let tweak = get_tweak_default(0);
    xts.encrypt_sector(&mut buffer, tweak);
    let _encrypted = buffer;
    xts.decrypt_sector(&mut buffer, tweak);

    assert_eq!(&buffer[..], &plaintext[..]);
}

#[test]
fn recrypt_no_remainder_256() {
    let plaintext = b"ATwAHLEVk WDPK2m5D1ZY9QpLyW 3aK9";
    assert_eq!(plaintext.len(), 32);
    let mut buffer = plaintext.to_owned();

    let xts = make_xts_aes_256(&hex(
        "000102030405060708090a0b0c0d0e0f000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f101112131415161718191a1b1c1d1e1f",
    ));

    let tweak = get_tweak_default(0);
    xts.encrypt_sector(&mut buffer, tweak);
    let _encrypted = buffer;
    xts.decrypt_sector(&mut buffer, tweak);

    assert_eq!(&buffer[..], &plaintext[..]);
}

// Test decrypting and encrypting random keys

#[test]
fn random_key_recrypt_128() {
    let plaintext = b"Yu9b5QgBck wBogw5ATwAHLEV YWDPK2mS";
    assert_eq!(plaintext.len(), 34);
    let mut buffer = plaintext.to_owned();

    for _ in 0..100 {
        let xts = make_xts_aes_128(&random_bytes(32));

        let tweak = get_tweak_default(0);
        xts.encrypt_sector(&mut buffer, tweak);
        let _encrypted = buffer;
        xts.decrypt_sector(&mut buffer, tweak);

        assert_eq!(&buffer[..], &plaintext[..]);
    }
}

#[test]
fn random_key_recrypt_128_no_remainder() {
    let plaintext = b"ATwAHLEVk WDPK2m5D1ZY9QpLyW 3aK9";
    assert_eq!(plaintext.len(), 32);
    let mut buffer = plaintext.to_owned();

    for _ in 0..100 {
        let xts = make_xts_aes_128(&random_bytes(32));

        let tweak = get_tweak_default(0);
        xts.encrypt_sector(&mut buffer, tweak);
        let _encrypted = buffer;
        xts.decrypt_sector(&mut buffer, tweak);

        assert_eq!(&buffer[..], &plaintext[..]);
    }
}

#[test]
fn random_key_recrypt_256() {
    let plaintext = b"Yu9b5QgBck wBogw5ATwAHLEV YWDPK2mS";
    assert_eq!(plaintext.len(), 34);
    let mut buffer = plaintext.to_owned();

    for _ in 0..100 {
        let xts = make_xts_aes_256(&random_bytes(64));

        let tweak = get_tweak_default(0);
        xts.encrypt_sector(&mut buffer, tweak);
        let _encrypted = buffer;
        xts.decrypt_sector(&mut buffer, tweak);

        assert_eq!(&buffer[..], &plaintext[..]);
    }
}

#[test]
fn random_key_recrypt_256_no_remainder() {
    let plaintext = b"ATwAHLEVk WDPK2m5D1ZY9QpLyW 3aK9";
    assert_eq!(plaintext.len(), 32);
    let mut buffer = plaintext.to_owned();

    for _ in 0..100 {
        let xts = make_xts_aes_256(&random_bytes(64));

        let tweak = get_tweak_default(0);
        xts.encrypt_sector(&mut buffer, tweak);
        let _encrypted = buffer;
        xts.decrypt_sector(&mut buffer, tweak);

        assert_eq!(&buffer[..], &plaintext[..]);
    }
}

// Independent vectors: Python `cryptography` (OpenSSL) encrypted each data unit,
// see tests/data/generate_vectors.py. They replace the upstream OpenSSL file
// fixtures, which the published package does not include.

#[test]
fn independent_openssl_vectors_encrypt_and_decrypt() {
    let mut checked = 0;
    for line in include_str!("data/vectors.txt").lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let (key, tweak, length, ciphertext) = (
            hex(fields[0]),
            hex(fields[1]),
            fields[2].parse::<usize>().unwrap(),
            hex(fields[3]),
        );
        let plaintext: Vec<u8> = (0..length).map(|i| (i * 7 + 3) as u8).collect();
        let tweak: [u8; 16] = tweak.try_into().unwrap();
        let mut encrypted = plaintext.clone();
        let mut decrypted = ciphertext.clone();
        match key.len() {
            32 => {
                let xts = make_xts_aes_128(&key);
                xts.encrypt_sector(&mut encrypted, tweak);
                xts.decrypt_sector(&mut decrypted, tweak);
            }
            64 => {
                let xts = make_xts_aes_256(&key);
                xts.encrypt_sector(&mut encrypted, tweak);
                xts.decrypt_sector(&mut decrypted, tweak);
            }
            other => panic!("unexpected key length {other}"),
        }
        assert_eq!(encrypted, ciphertext, "encrypt {length} bytes, {line:.80}");
        assert_eq!(decrypted, plaintext, "decrypt {length} bytes, {line:.80}");
        checked += 1;
    }
    assert_eq!(checked, 22);
}

// The batched block path against the upstream one-block-at-a-time loop.

/// The upstream sector transform: each whole block whitened, run through the
/// cipher and whitened again on its own, then ciphertext stealing.
fn reference_sector<C: BlockEncrypt + BlockDecrypt + BlockCipher>(
    cipher_1: &C,
    cipher_2: &C,
    sector: &mut [u8],
    tweak: [u8; 16],
    encrypt: bool,
) {
    fn double(tweak: [u8; 16]) -> [u8; 16] {
        let value = u128::from_le_bytes(tweak);
        ((value << 1) ^ ((value >> 127) * 0x87)).to_le_bytes()
    }
    fn whiten(block: &mut [u8], tweak: &[u8; 16]) {
        block
            .iter_mut()
            .zip(tweak)
            .for_each(|(byte, key)| *byte ^= key);
    }
    let crypt = |block: &mut [u8], tweak: &[u8; 16]| {
        whiten(block, tweak);
        if encrypt {
            cipher_1.encrypt_block(GenericArray::from_mut_slice(block));
        } else {
            cipher_1.decrypt_block(GenericArray::from_mut_slice(block));
        }
        whiten(block, tweak);
    };
    let mut tweak = tweak;
    cipher_2.encrypt_block(GenericArray::from_mut_slice(&mut tweak));
    let blocks = sector.len() / 16;
    let remaining = sector.len() % 16;
    let whole = if remaining == 0 { blocks } else { blocks - 1 };
    for block in sector.chunks_exact_mut(16).take(whole) {
        crypt(block, &tweak);
        tweak = double(tweak);
    }
    if remaining != 0 {
        let (first, second) = if encrypt {
            (tweak, double(tweak))
        } else {
            (double(tweak), tweak)
        };
        let mut block: [u8; 16] = sector[16 * (blocks - 1)..16 * blocks].try_into().unwrap();
        crypt(&mut block, &first);
        let mut last = [0u8; 16];
        last[..remaining].copy_from_slice(&sector[16 * blocks..]);
        last[remaining..].copy_from_slice(&block[remaining..]);
        crypt(&mut last, &second);
        sector[16 * (blocks - 1)..16 * blocks].copy_from_slice(&last);
        sector[16 * blocks..].copy_from_slice(&block[..remaining]);
    }
}

fn compare_with_reference<C: BlockEncrypt + BlockDecrypt + BlockCipher + KeyInit + Clone>(
    key_len: usize,
) {
    let mut rng = rand::thread_rng();
    // Every length up to three batches, then larger units around batch edges.
    let lengths = (16..=1600).chain([4096, 4111, 8192, 8203]);
    for length in lengths {
        let key = random_bytes(2 * key_len);
        let cipher_1 = C::new(GenericArray::from_slice(&key[..key_len]));
        let cipher_2 = C::new(GenericArray::from_slice(&key[key_len..]));
        let xts = Xts128::new(cipher_1.clone(), cipher_2.clone());
        let tweak = get_tweak_default(rng.gen::<u128>());
        let data = random_bytes(length);
        for encrypt in [true, false] {
            let mut ours = data.clone();
            let mut reference = data.clone();
            if encrypt {
                xts.encrypt_sector(&mut ours, tweak);
            } else {
                xts.decrypt_sector(&mut ours, tweak);
            }
            reference_sector(&cipher_1, &cipher_2, &mut reference, tweak, encrypt);
            assert!(ours == reference, "length {length}, encrypt {encrypt}");
        }
    }
}

#[test]
fn batched_blocks_match_one_block_at_a_time_128() {
    compare_with_reference::<Aes128>(16);
}

#[test]
fn batched_blocks_match_one_block_at_a_time_256() {
    compare_with_reference::<Aes256>(32);
}

#[test]
fn areas_match_sectors_with_their_own_tweaks() {
    let xts = make_xts_aes_128(&random_bytes(32));
    // The 311-byte tail is a short final sector of every size, stealing included.
    let data = random_bytes(16 * 1024 + 311);
    for sector_size in [32, 512, 4096] {
        let mut area = data.clone();
        xts.decrypt_area(&mut area, sector_size, 77, get_tweak_default);
        let mut sectors = data.clone();
        for (index, sector) in sectors.chunks_mut(sector_size).enumerate() {
            xts.decrypt_sector(sector, get_tweak_default(77 + index as u128));
        }
        assert!(area == sectors, "sector size {sector_size}");
    }
}
