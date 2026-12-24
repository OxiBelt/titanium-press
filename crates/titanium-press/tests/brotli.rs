//! Brotli decoder tests: streams of the reference encoder, split in many
//! ways, cut short, changed and with limits.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use common::{Stream, drive, text};
use titanium_press::brotli::{DecodeOptions, Decoder, FormatError, decompress};
use titanium_press::deflate::{DecodeError, Progress, Status};

impl Stream for Decoder {
    fn step(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, DecodeError> {
        self.decompress(input, output)
    }
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

const ENGLISH: &str = "It was the best of times, it was the worst of times, it was the age of \
    wisdom, it was the age of foolishness, it was the epoch of belief, it was the epoch of \
    incredulity, it was the season of Light, it was the season of Darkness, it was the spring \
    of hope, it was the winter of despair";

/// Text, numbers in decimal and in binary, and upper-case text, so that the
/// encoder makes several blocks and contexts.
fn mixed() -> Vec<u8> {
    let mut data = text(400, 7);
    for i in 0..100u32 {
        data.extend_from_slice(format!("{i};{}\n", i * i * 7919 % 10_007).as_bytes());
    }
    for i in 0..300u32 {
        data.extend_from_slice(&(i * i * 3 + 1000).to_le_bytes());
    }
    data.extend_from_slice(&text(300, 7).to_ascii_uppercase());
    data
}

/// Short streams of the reference encoder 1.2.1 and what they decode to:
/// empty and stored ones, and the qualities 0, 1, 5 and 11 with windows of
/// 10, 16 and 22 bits.
fn short_streams() -> Vec<(Vec<u8>, Vec<u8>)> {
    let fox = b"The quick brown fox jumps over the lazy dog";
    let runs = [&b"xxxxxxxxxx"[..], b"yyyyyyyyyy", &[b'x'; 500]].concat();
    [
        ("3b", &b""[..]),
        ("a101", b""),
        ("0b00805803", b"X"),
        ("210000045803", b"X"),
        (FOX_11, fox),
        (FOX_5, fox),
        (RUNS_0, &runs),
        (RUNS_1, &runs),
        (RUNS_11, &runs),
        (ENGLISH_1, ENGLISH.as_bytes()),
        (ENGLISH_5, ENGLISH.as_bytes()),
        (ENGLISH_11, ENGLISH.as_bytes()),
    ]
    .map(|(stream, data)| (hex(stream), data.to_vec()))
    .to_vec()
}

/// Longer ones, with several block types and context maps.
fn long_streams() -> Vec<(Vec<u8>, Vec<u8>)> {
    [MIXED_5, MIXED_11]
        .map(|stream| (hex(stream), mixed()))
        .to_vec()
}

fn options(max_output: u64) -> DecodeOptions {
    DecodeOptions {
        max_output: Some(max_output),
    }
}

/// Checks one-shot and streaming decoding with several splits.
fn check(input: &[u8], expected: &Result<Vec<u8>, DecodeError>) {
    let whole = decompress(input, &DecodeOptions::default());
    assert_eq!(&whole, expected, "one-shot");
    for (cuts, outs) in [
        (&[1usize][..], &[1usize][..]),
        (&[1], &[1 << 16]),
        (&[1 << 16], &[1]),
        (&[1 << 16], &[1 << 16]),
        (&[60, 3], &[700, 3]),
    ] {
        let split = drive(&mut Decoder::new(), input, cuts, outs);
        assert_eq!(&split, expected, "{cuts:?} {outs:?}");
    }
}

#[test]
fn reference_streams_decode() {
    for (stream, data) in short_streams().into_iter().chain(long_streams()) {
        check(&stream, &Ok(data));
    }
}

#[test]
fn every_split_gives_the_same_output() {
    let mut out = vec![0; 1000];
    for (stream, data) in short_streams() {
        for cut in 0..=stream.len() {
            // Also stop at every eleventh byte of the output.
            for room in (0..=data.len()).step_by(11).chain([1000]) {
                let mut decoder = Decoder::new();
                let first = decoder.decompress(&stream[..cut], &mut out[..room]);
                let first = first.unwrap();
                let (_, rest) = out.split_at_mut(first.produced);
                let second = decoder.decompress(&stream[first.consumed..], rest);
                let second = second.unwrap();
                assert_eq!(second.status, Status::Done, "{cut} {room}");
                assert_eq!(first.consumed + second.consumed, stream.len());
                assert_eq!(out[..first.produced + second.produced], data);
            }
        }
    }
    for (stream, data) in long_streams() {
        let data = Ok(data);
        for cut in 1..stream.len() {
            let result = drive(&mut Decoder::new(), &stream, &[cut], &[4096]);
            assert_eq!(result, data, "{cut}");
        }
    }
}

#[test]
fn a_part_of_a_stream_is_truncated() {
    let mut out = vec![0; 4096];
    for (stream, data) in short_streams().into_iter().chain(long_streams()) {
        for len in 0..stream.len() {
            let cut = &stream[..len];
            let error = Err(DecodeError::Truncated);
            assert_eq!(decompress(cut, &DecodeOptions::default()), error, "{len}");
            let mut decoder = Decoder::new();
            let progress = decoder.decompress(cut, &mut out).unwrap();
            assert_eq!(progress.status, Status::NeedsInput);
            assert_eq!(progress.consumed, len);
            assert_eq!(out[..progress.produced], data[..progress.produced]);
            assert!(!decoder.is_done());
        }
    }
}

#[test]
fn bytes_behind_a_stream_are_left() {
    let mut out = vec![0; 4096];
    for (stream, data) in short_streams().into_iter().chain(long_streams()) {
        for more in [1, 7, 8, 100] {
            let longer = [&stream[..], &vec![0x5a; more]].concat();
            check(&longer, &Err(DecodeError::TrailingData));
            let mut decoder = Decoder::new();
            let progress = decoder.decompress(&longer, &mut out).unwrap();
            let expected = Progress {
                consumed: stream.len(),
                produced: data.len(),
                status: Status::Done,
            };
            assert_eq!(progress, expected);
            // More calls do nothing.
            let progress = decoder.decompress(&longer[stream.len()..], &mut out);
            let expected = Progress {
                consumed: 0,
                produced: 0,
                status: Status::Done,
            };
            assert_eq!(progress, Ok(expected));
        }
    }
}

#[test]
fn the_output_limit_is_exact() {
    for (stream, data) in short_streams().into_iter().chain(long_streams()) {
        let len = data.len();
        for max in (0..len).step_by(1 + len / 60).chain([len, len + 1]) {
            let options = options(max as u64);
            let expected = if max < len {
                Err(DecodeError::OutputLimit)
            } else {
                Ok(data.clone())
            };
            assert_eq!(decompress(&stream, &options), expected, "{max}");
            for (cuts, outs) in [(&[1usize][..], &[1usize][..]), (&[4096], &[4096])] {
                let mut decoder = Decoder::with_options(options);
                assert_eq!(drive(&mut decoder, &stream, cuts, outs), expected, "{max}");
            }
        }
    }
}

#[test]
fn changed_streams_have_one_result() {
    let changed = |stream: &[u8], bit: usize| {
        let mut stream = stream.to_vec();
        stream[bit / 8] ^= 1 << (bit % 8);
        stream
    };
    let check = |stream: &[u8]| {
        // A change can make the output much longer.
        let options = options(5000);
        let whole = decompress(stream, &options);
        for (cuts, outs) in [
            (&[17usize, 1, 90][..], &[33usize, 500][..]),
            (&[4096], &[8192]),
        ] {
            let split = drive(&mut Decoder::with_options(options), stream, cuts, outs);
            assert_eq!(split, whole);
        }
    };
    for (stream, _) in short_streams() {
        for bit in 0..8 * stream.len() {
            check(&changed(&stream, bit));
        }
    }
    for (stream, _) in long_streams() {
        for bit in (0..8 * stream.len()).step_by(31) {
            check(&changed(&stream, bit));
        }
    }
}

#[test]
fn a_reset_decoder_starts_over() {
    let mut out = vec![0; 4096];
    let mut decoder = Decoder::new();
    for (stream, data) in short_streams().into_iter().chain(long_streams()) {
        // In the middle, at the end and behind an error.
        for input in [&stream[..stream.len() / 2], &stream, &[0x11]] {
            let _ = decoder.decompress(input, &mut out);
            decoder.reset();
            assert_eq!((decoder.is_done(), decoder.total_out()), (false, 0));
            assert_eq!(
                drive(&mut decoder, &stream, &[100], &[77]),
                Ok(data.clone())
            );
            assert_eq!(decoder.total_out(), data.len() as u64);
            decoder.reset();
        }
    }
}

#[test]
fn errors_stay_and_have_a_text() {
    let mut decoder = Decoder::new();
    let error = DecodeError::Brotli(FormatError::InvalidWindowBits);
    for input in [&[0x11][..], &[0x3b]] {
        assert_eq!(decoder.decompress(input, &mut []), Err(error.clone()));
    }
    assert_eq!(error.to_string(), "invalid Brotli window size");
}

// The number is the quality.
const FOX_5: &str = "\
    4205008098db28d5ab61a1284e459e93c99fa3e80255652bc90af385379e8ec88bb2da98e0563b30a6baff109800";
const FOX_11: &str = "\
    0b158054686520717569636b2062726f776e20666f78206a756d7073206f76657220746865206c617a7920646f67\
    03";
const RUNS_0: &str = "\
    83030100a0f0f2feefaa7fcfbdd53da3babc8de1ae78b1b0b0b0b1b1aa9719d5c1870f3f0683c138ce64550d0683\
    c1603098439d11a9288dc261a19d64ef09dc66f46eb4cbbf946e06";
const RUNS_1: &str = "83030100a0f0f260038e02e6c3486136800b7058c1d87e6906";
const RUNS_11: &str = "1b0702f8a5f0f2ea20c60a000404c05b01";
const ENGLISH_1: &str = "\
    0b8e000080aaaaaaeaff7415b8fbe5e81703b0cb45cd945595c1d4441444c441c1cd764f297f156bd7301c0e870f\
    80c300836d30cf90b09f236597901c900b91624d922fe223a4cdb7395ef0d2e14136a3da2bf2a645339b8ca188dd\
    2eb1ec1e815c9844d3f9f08a7a3bea6f32ff472c8112a60bc8937d249fc7b7f8f37b24b19cda75c4b0059bdf9b9a\
    70b12615b10a7d";
const ENGLISH_5: &str = "\
    1b1c0100c4665baaac7f891fbf949fc0c354cf01eea7e50e801ff5f63b78f9df5eec31a016378f5b18586ee93651\
    f0f1f151255a77c37e8755af25479b2c82527ec946f01cd14694632e7985d2f664dcfe4181cbd31ec9e192178735\
    91b67e42ebe4690ffe44d6afd0c06e862f2bddf719e7d98a0702ef32b82a09d6a1c9f2cfc602";
const ENGLISH_11: &str = "\
    1b1c016044b7797c872e14aa492b245b9e5880505f691cc513daed82094c86e3e9e6182862311b2cf2c3192b9f5e\
    40987aa0f7ea96ada3e6713d733f3be55ca841ce7c63438a81a245b8ce7da34ca43dfc81eec797880b87a903a663\
    ad07430ce10e160cb20be9d07602";
const MIXED_5: &str = "\
    1b710a2352937a005047eac29f3fff7e2fd73a2511229b73b4b437dd8bfa7d7bdfdddf522ea5b7b73b6567cf4824\
    92382412491c12892c55962a89432291c4214b95c43184a75d9a111d7c4f4f0a5c4455c6179da79c174c542d335a\
    30872d3c283882e2d49a96714821a410356f3c80cfe0c28317621fcf1e1a4f8800a6fff0896cc67e87a27d34c981\
    adb7ef7119711afeb5f187fef2c772df3a1cc7f3dbb7d4e2d3d54fbd6357b443d3f42feef5f337cf8ad5350d3de6\
    a7de472cf2813756f9a94b9c534e6b85db5fdef590d7b7e8dfb9df3f78feb53cab03eb54fc78af53cadff0e399ea\
    f2ceb556fa3d6a3abab3f9ab236339345f1a6da498ef7d6f70dddabe27589b79ac79bbf36ffbe67bfda3ca6ace58\
    e27d3c27b6eb988e7efd4f2c53b5d55d7a31e73feffbf2c75b19657c1fd2d7a5aa39ebae6cbf5fd425debaf2dae3\
    b0c3772ea0a8475b6cf9e43e4edbd1f407b394e39d3aab3baf16ef826f3beca9dbff05098192c08a418bf2ce8111\
    a5b5062bde6b0227215a0d5e6c8c118284e01d44f1d67b606156a04894b1019492e08c05a5859d75a08c04130994\
    1545864139719a417971d111a8209ed9818a62d85b502c3e780b9ac49918412be1680d682d4a39d046bcd60eb495\
    a81c8376e25805d05ed891071d247290b328160f9f2c4e6b0b86442be5c128b1d130182dc6440fc6c4f9cd168c95\
    c0de8371629835182f2e5a0613c4384360a204b21a0c8b079716d4218b49504bd64853b566172b54c9f27cc440d5\
    541fa896dabc500faf776acb90cfa991d58b517bd6d269438a9bd24ad65e8456338641689211f0ca34ed5af6cd2c\
    06ba314ff7bdc58a83d2d6c321edf48642ef425de99b76399b3ede443b7d3d9c15ba87c4a4d12d559ad2dd85d1e3\
    4e6aa3772554e89b1667bde9ac7b61bb559a39dbf10d956d7a4865d3d452844d27b504dbad28a66cb731285b67da\
    836db3055c0f9d17ab8c876a3146cd327486a4e57931349b84300e6f62cee85af78171cb7b0463c0616074d5aab0\
    cfeb8334f639f160dfec01d7bb2df94ca729a2c38565d4b8ec9eea80fd57bcc09c3d32da45cf3ec15feed704f83b\
    01d626c0640aec9e02320596a6c0ad29f07a0a7c9902db67c0d519f068067c9d013a07dc99037ecd0157e6819579\
    e0d802f06801d8b608dc5b04f611784d20d701abeb809beb81dd1b808f1b80e58dc0b94dc0af4dc0bbcdc0f216e0\
    f25660f736e0df3660753bf061c7ca4e4f77b9b7dbdd3d1eedf56c9f95fdedd3811cb4ee303d52d78fae1cf3f9b8\
    ed27ebda2939edff194be7bc3f6ff745b72f591bda8d1af161db345fd26b68a664db9243cdabdff952a80867265d\
    a1cc6434e5a40a2dd01a9b33a2ad722d51c569aa9baed59c6229b5a79cd1c4e766625b225aebd6b6ad699f8e6a75\
    d1ad5b1de921bd75edcbe85f3983648884e1f49122c798394ea589b64e6e829ee9c6ce923ab71ecf974594a5cc2b\
    eaf62a59abef06ea668db689dd09dde3cbbef6fa608e787ddc9753859e938b1a5da15eabbe37e58edbf7991f539e\
    99f9d2e337523fb4b19ff38df0cbd6bf679510c40c2f0444fa21400f44404228627a040272a21160c421a06b12b1\
    151ca9ac5b75b56a7b51cf9a46ba65342227053ee30cbaf6f0623347a63b4dd5cc2cb5a489ad2dda9936e920b0ab\
    d49ed5b4af0c746528f3a82a1a2793fcd6a9b36c992776b1a1cb7d59ddda6ec8166d77fab2b7861e92e3b69ca65e\
    a8df57e486a2bbcc8f5c7966e66b4d3f48fdda027fe5dfb433a8096cf5338125c12633224c606a8c09e8892630a7\
    82c9755513d8530ba3becf6962731085ba51d6f05ed8d572e8a6b5236569ae6b1b46c7cae92e7d240ca20f1739d6\
    cc492a4db7754e131665b9b16ba56eaec73b641fe508f3a9ba7d5e0c7d6f511f68f44cec1be8275fbeb7d77f67a0\
    2878ed8f822fa12840a351331251d0a8220ad4ea28e85b17b59ecaed6c668cc29869f55891aa195bee450b427b5b\
    bbb64a7d3248e448faf84ad065b69c458c15baae17bbcd913dba1d6eb54ee58235d774bb5bc41379edf347c68fda\
    f3df3fc9c70bcc09f602bad90b4c4df0024ec126400b2f392845233448c8120b0541f5c812c640174bb92819b238\
    c3d334e78632e5d268971d920e0bcf41d145c902740a36013a2129ba28025a3111b39350d20827c58bd08a716e2b\
    277b025c9a9d5049055218ae41a7dd82891e5e832a46114e118aae5a2bfd1e65515895d648458404df7c69b411dc\
    ea94651adab7b69d13accd3c46bb59556338daf3fa4711a4558404742a2e153276015338bba6420223258ac5dc50\
    143551966d5abc9551c6651ef3b01849ab75375d";
const MIXED_11: &str = "\
    1b710a23526ede86f8ab04ee5cc52122a0d9f83d04a1104bc1b71f21c9acc9a6f91a7542be7fa7c21c013ae24efc\
    7d17125aa75bb58f445231091289a40e894452874422a9432291544c82bc6f12247548e4caad43de370992ba1d80\
    0300402d0104064c3af50a1d697eef86e7bff6aa741f3b660ba0ccae0060eb5abe653b0d1089a5d3001a063f4d69\
    0454e4098081dc16874860bd1a4e4187d328baa701ff57efdc324afa69e3ef8b16689e0139ef8f27793cc13e9611\
    944fcec5176c1f714f873925450c7b95c17872c3347ea85169503798a26f9b468ebd758dfc5de727bade66c19212\
    dcbdd0f8926093d5f7401dd47db3acb09d9835a053f7bed98caa37b3434fce6f8123e539f7862d3eba6ffa50dad4\
    018d7b3d1bbe675ab1cb8626336da01763c8606eb2dd81c93c27fa0219b7b107e9fbca12de39a34724be3e39b926\
    ceefc6b73997b95cbccbde1a4798a3e039f536bcbecea9ec7ffbfd33caa752b46bc980abbb63bcdb19f4fd74ace7\
    ffe37cb78cf7ce6ec85245a50b7351e52326aa2d0ea3e0c367d4b8128aa2d9aaedf474e2bc123ff88676a2e4bd9b\
    9d26fea3ac1facdb5524e0ed668cbfa8e768aa8e588bb9c777b754f19ee27e4766f704d25db544791e8a36f01bf0\
    dd4e9baedda021f5aee1f18cc27522db6f723ac002f731bd8836d16cc53c27b062324aca986956354eb7ce883eff\
    35d720f1ee2d3e2f7729f802cb0946ab107cf299b2a1ab2ec65c32e8ef9ec1cd6eb40bec133c7e56c1e3f58a8d9f\
    9dd827945ad116463b3111c418c40dfae0da462518fb046c2bdef583a732b7992ea5ad28d771f7aed73b6e7ad4a8\
    a5a942dce3ae8f587f71da6da9e2cdd10fe254885fda62c70f865ab42bf51cccc710e3c3e3293d7dd3efa2cd765d\
    ff7b7e3de3a3d9082d2971a105f64337e2e8198c27310626b7e9d7f7f50cf5f47c0d1bbdff782a4b6093eb6297e3\
    2bef0e525069a9ea8a6a2740ab2cac6f12ac86620578593144a110b28c08aa48065d4e0b03606ba3e124f0c56604\
    1a518e0490ebe450aca808cd84ce6018312196376c16c70317e309084842351124f62421c854e488c28b92a2b6d0\
    003a3d3dcfa061c2cc1a569e4dcf01b82cdc14af171f12500911229ea2505c2d494a0b64b19c8702abe44d05aa19\
    35182d930ed2b31a70464e13602eb7a4adcdb6d85ee244bbd8dc80a7d69bf39505a0205128132e8c8231e2783651\
    9182d30c99648eef3c58a82c21caed95a846574f35495b41877b37dfeb18c0c38e317ed27d162c4897a935dd26da\
    b1ef13c7ca3378e9fb867c303ce337c517fb1b31202004114230d02278842443e330b5b880d0464253486830bd99\
    99669773037ea7102766954272262546cda805f5bc19b1661e56d84ee04cbaabbda1bf673011a18a41095e2954a6\
    251714e9cbf82a4d3d6ed674f03dfa41306699a2e6bd96d1866a9738f23c83d7ea07f255f085ffe2011c0be10d16\
    2219d1191c132122b352730c4e56c02d17a045cd52585ea24a6bd9f481a9d68ab397b9222f5100132a8c8609e234\
    365b5188cb0c356493ef76d8ab1c2626ed736845b7451d48cfc08dfb13ffeef80d06de01c9c3bba3011c291145a1\
    a3432c762e4250290e657d2b935a06036ca6b0659dc55e304018cec48a525096ac902bd7d681565b373d2499c4f3\
    e6357a577e02ae9d8fdc87f53f080cc404cba018b1ffa97a628948a16f3d5932e4e80e31ae7f74b2b84e5f3de084\
    0dc6f887a12f9b5ba1760a1ecd5e45309e1ca8c60f253235aa0a9de5d1a1e5d85b673ffeeffc44954b4d68128c53\
    13b53f301669791aeaa0ee9b69ba6558cd0619baf7cd66443e6318d4e4fc081c29cf99e7165b6ffee94349951b24\
    cebc0bb6469abef28224d5b5a387d6b88d5178bb0393f508f4bbb96333fd31f3dc62ebcd8f0b";
