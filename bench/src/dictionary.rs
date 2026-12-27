//! RFC 9842 preparation and repeated use with two dictionaries for each
//! input. Keep the source bytes and the compressed stream fixed across
//! execution modes, including the pool's warm-up call.

use std::num::NonZeroUsize;

use titanium_press::deflate::Status;
use titanium_press::dictionary::{Dictionary, PreparedDictionary};
use titanium_press::pool::ContextPool;
use titanium_press::{dcb, dcz};

use crate::experiments::{allocated, fail, row};
use crate::timing::measure;
use crate::{Config, Input, Row};

#[derive(Clone, Copy)]
enum Coding {
    Dcb,
    Dcz,
}

#[derive(Clone, Copy)]
enum Mode<'a> {
    OneShot,
    Parallel(NonZeroUsize),
    Pool(&'a ContextPool),
}

impl Mode<'_> {
    fn name(self) -> &'static str {
        match self {
            Self::OneShot => "one-shot",
            Self::Parallel(_) => "parallel-2",
            Self::Pool(_) => "pool",
        }
    }
}

impl Coding {
    fn name(self) -> &'static str {
        match self {
            Self::Dcb => "dcb",
            Self::Dcz => "dcz",
        }
    }

    fn encode(self, mode: Mode<'_>, data: &[u8], dict: &PreparedDictionary) -> Vec<u8> {
        match mode {
            Mode::OneShot => match self {
                Self::Dcb => dcb::compress_with(data, dict, &Default::default()).unwrap(),
                Self::Dcz => dcz::compress_with(data, dict, &Default::default()).unwrap(),
            },
            Mode::Parallel(n) => match self {
                Self::Dcb => {
                    dcb::compress_parallel_with(data, dict, &Default::default(), n).unwrap()
                }
                Self::Dcz => {
                    dcz::compress_parallel_with(data, dict, &Default::default(), n).unwrap()
                }
            },
            Mode::Pool(pool) => {
                let mut encoder = match self {
                    Self::Dcb => pool.dcb_encoder(dict.clone(), Default::default()),
                    Self::Dcz => pool.dcz_encoder(dict.clone(), Default::default()),
                }
                .unwrap();
                let mut output = Vec::new();
                encoder.write(data, &mut output);
                encoder.finish(&mut output);
                output
            }
        }
    }

    fn decode(self, mode: Mode<'_>, data: &[u8], dict: &Dictionary) -> Vec<u8> {
        match mode {
            Mode::OneShot => match self {
                Self::Dcb => dcb::decompress_with(data, dict, &Default::default()).unwrap(),
                Self::Dcz => dcz::decompress_with(data, dict, &Default::default()).unwrap(),
            },
            Mode::Parallel(n) => match self {
                Self::Dcb => {
                    dcb::decompress_parallel_with(data, dict, &Default::default(), n).unwrap()
                }
                Self::Dcz => {
                    dcz::decompress_parallel_with(data, dict, &Default::default(), n).unwrap()
                }
            },
            Mode::Pool(pool) => {
                let mut decoder = match self {
                    Self::Dcb => pool.dcb_decoder(dict.clone(), Default::default()),
                    Self::Dcz => pool.dcz_decoder(dict.clone(), Default::default()),
                }
                .unwrap();
                let mut rest = data;
                let mut output = Vec::new();
                loop {
                    let start = output.len();
                    output.resize(start + (64 << 10), 0);
                    let p = decoder.decompress(rest, &mut output[start..]).unwrap();
                    output.truncate(start + p.produced);
                    rest = &rest[p.consumed..];
                    match p.status {
                        Status::Done if rest.is_empty() => return output,
                        Status::NeedsOutput if p.consumed + p.produced > 0 => {}
                        _ => fail("incomplete pooled dictionary decode"),
                    }
                }
            }
        }
    }
}

/// Measures a single operation, counting heap requests in a separate
/// call. Inputs, expected bytes, and the pool are set up before timing.
struct Series<'a> {
    input: &'a Input,
    relation: &'static str,
    implementation: &'static str,
    compressed: usize,
    config: &'a Config,
    rows: &'a mut Vec<Row>,
}

impl Series<'_> {
    fn record<T>(&mut self, mode: &str, run: impl Fn() -> T) {
        let sample = measure(self.config.budget, &run);
        let bytes = allocated(run);
        self.rows.push(row(
            "dictionary",
            self.input,
            self.implementation,
            mode,
            self.relation.to_owned(),
            self.compressed,
            sample,
            bytes,
        ));
    }
}

fn resource(data: &[u8], related: bool) -> Vec<u8> {
    let len = data.len().min(16 << 20);
    if related {
        let mut bytes = data[..len].to_owned();
        for byte in bytes.iter_mut().step_by(257) {
            *byte ^= 0x5a;
        }
        bytes
    } else {
        let mut state = 0xbadc_0ffe_e0dd_f00du64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }
}

pub(crate) fn run(input: &Input, config: &Config, rows: &mut Vec<Row>) {
    if input.data.len() < 8 {
        eprintln!("  skipping dictionary experiment on fewer than eight bytes");
        return;
    }
    let cap = if config.quick { 512 << 10 } else { 64 << 20 };
    let truncated;
    let input = if input.data.len() > cap {
        truncated = Input {
            name: input.name.clone(),
            data: input.data[..cap].to_owned(),
        };
        &truncated
    } else {
        input
    };
    for (relation, related) in [("related", true), ("unrelated", false)] {
        let raw = Input {
            name: input.name.clone(),
            data: resource(&input.data, related),
        };
        let dict = Dictionary::new(&raw.data).unwrap();
        let prepared = dict.prepare();
        if prepared.bytes() != raw.data {
            fail("dictionary preparation");
        }
        let mut setup = Series {
            input: &raw,
            relation,
            implementation: "shared",
            compressed: 0,
            config,
            rows,
        };
        setup.record("copy-and-hash", || Dictionary::new(&raw.data).unwrap());
        setup.record("index", || dict.prepare());

        for coding in [Coding::Dcz, Coding::Dcb] {
            let packed = coding.encode(Mode::OneShot, &input.data, &prepared);
            let mut series = Series {
                input,
                relation,
                implementation: coding.name(),
                compressed: packed.len(),
                config,
                rows,
            };
            let pool = ContextPool::new(1);
            let parallel = Mode::Parallel(NonZeroUsize::new(2).unwrap());
            for mode in [Mode::OneShot, parallel, Mode::Pool(&pool)] {
                let encode = || coding.encode(mode, &input.data, &prepared);
                let decode = || coding.decode(mode, &packed, &dict);
                if encode() != packed || decode() != input.data {
                    fail(&format!(
                        "{} {} on {}",
                        coding.name(),
                        mode.name(),
                        input.name
                    ));
                }
                series.record(&format!("encode-{}", mode.name()), encode);
                series.record(&format!("decode-{}", mode.name()), decode);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timing::Budget;

    #[test]
    fn both_relations_and_all_execution_modes() {
        let input = Input {
            name: "example".into(),
            data: b"a repeated paragraph that changes slightly".repeat(300),
        };
        let config = Config {
            quick: true,
            budget: Budget {
                min_runs: 1,
                max_runs: 1,
                min_time: std::time::Duration::ZERO,
            },
        };
        let mut rows = Vec::new();
        run(&input, &config, &mut rows);
        assert_eq!(rows.len(), 28);
        for relation in ["related", "unrelated"] {
            let series = || rows.iter().filter(|r| r.parameter == relation);
            assert_eq!(series().filter(|r| r.compressed == 0).count(), 2);
            for coding in ["dcb", "dcz"] {
                let mut sizes = series()
                    .filter(|r| r.implementation == coding)
                    .map(|r| r.compressed);
                let first = sizes.next().unwrap();
                assert!(first > 0);
                assert_eq!(sizes.collect::<Vec<_>>(), [first; 5]);
            }
        }
    }
}
