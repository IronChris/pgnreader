//! Temporary diagnostic: compare shakmaty move generation against the
//! standard CPW perft corpus. Run with: cargo test corpus -- --nocapture
#[cfg(test)]
mod corpus {
    use shakmaty::fen::Fen;
    use shakmaty::{CastlingMode, Chess, FromSetup};

    fn pos(fen: &str) -> Chess {
        Chess::from_setup(
            fen.parse::<Fen>().unwrap().into_setup(),
            CastlingMode::Standard,
        )
        .unwrap()
    }

    #[test]
    fn print_corpus() {
        let cases: &[(&str, &str, &[u64])] = &[
            (
                "startpos",
                "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1",
                &[20, 400, 8902, 194728],
            ),
            (
                "cpw2",
                "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1",
                &[14, 191, 2812, 43238],
            ),
            (
                "cpw3",
                "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1",
                &[48, 2039, 97862],
            ),
            (
                "cpw4",
                "rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8",
                &[44, 1486, 62379],
            ),
            (
                "cpw5",
                "r4rk1/1pp1qppp/p1np1n2/2b1p1B1/2B1P1b1/P1NP1N2/1PP1QPPP/R4RK1 w - - 0 10",
                &[46, 2079, 89890],
            ),
        ];
        for (name, fen, expected) in cases {
            let p = pos(fen);
            for (d, want) in expected.iter().enumerate() {
                let got = shakmaty::perft(&p, d as u32 + 1);
                let mark = if got == *want { "OK " } else { "MISMATCH" };
                println!(
                    "{} depth{}: got {} want {} {}",
                    name,
                    d + 1,
                    got,
                    want,
                    mark
                );
            }
        }
    }
}
