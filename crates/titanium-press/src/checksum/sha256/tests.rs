use super::*;

fn hex(value: [u8; 32]) -> String {
    value.iter().map(|b| format!("{b:02x}")).collect()
}

/// The examples of FIPS 180-4 and of the NIST test vectors for it.
#[test]
fn nist_vectors() {
    let long = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmn\
        hijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
    let vectors: [(&[u8], &str); 7] = [
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            long,
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        ),
        (
            &[0xbd],
            "68325720aabd7c82f30f554b313d0570c95accbb7dc4b5aae11204c08ffe732b",
        ),
        (
            &[0xc9, 0x8c, 0x8e, 0x55],
            "7abc22c0ae5af26ce93dbb94433a0e0b2e119d014f8e7f65bd56c61ccccd9504",
        ),
        (
            &[0; 55],
            "02779466cdec163811d078815c633f21901413081449002f24aa3e80f0b88ef7",
        ),
    ];
    for (data, want) in vectors {
        assert_eq!(hex(Sha256::checksum(data)), want);
    }
    if !cfg!(miri) {
        let mut sha = Sha256::new();
        for _ in 0..1000 {
            sha.update(&[b'a'; 1000]);
        }
        let want = "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0";
        assert_eq!(hex(sha.value()), want);
    }
}

/// The hash of all hashes of the first 0 to 300 bytes of a sequence, from
/// Python's `hashlib`.
#[test]
fn every_length_around_the_block_size() {
    let data: Vec<u8> = (0..300_u32).map(|i| (i * 7 + i / 3) as u8).collect();
    let mut all = Sha256::new();
    for len in 0..=data.len() {
        all.update(&Sha256::checksum(&data[..len]));
    }
    let want = "77c90791a3e68a899fdb5a187a996e92796ab8661dbe548658f2105ef7a4e88e";
    assert_eq!(hex(all.value()), want);
}

#[test]
fn any_split_gives_the_same_hash() {
    let data: Vec<u8> = (0..200_u32).map(|i| (i * i / 5) as u8).collect();
    let want = Sha256::checksum(&data);
    for first in 0..=data.len() {
        for second in [0, 1, 55, 63, 64, 65] {
            let second = (first + second).min(data.len());
            let mut sha = Sha256::new();
            sha.update(&data[..first]);
            sha.update(&data[first..second]);
            // To ask for the value changes nothing.
            assert_eq!(sha.value(), Sha256::checksum(&data[..second]));
            sha.update(&data[second..]);
            assert_eq!(sha.value(), want, "{first} {second}");
        }
    }
}
