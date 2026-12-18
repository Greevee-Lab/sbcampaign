// SPDX-License-Identifier: AGPL-3.0-only
//! W824: frame format, payloads, bounds and a fuzz test of the extension
//! channel. No network, no database.

use super::*;
use crate::command::CampaignCodec;
use bytes::BytesMut;
use tokio_util::codec::Decoder;

fn lobby() -> BotPlanRequest {
    BotPlanRequest {
        turn: 6,
        map: 2,
        sides: [
            PlanSideRequest {
                faction: SideFaction::Prf,
                bot_slots: 2,
                humans: vec![PlanHuman { account: 13_500_001, vt_type: 18 }],
            },
            PlanSideRequest { faction: SideFaction::Hsd, bot_slots: 3, humans: vec![] },
        ],
    }
}

fn result() -> BotResultReport {
    BotResultReport {
        plan_id: 0x0102_0304_0506_0708,
        fallback: false,
        winner: Winner::Side1,
        turn: 6,
        map: 2,
        factions: [SideFaction::Prf, SideFaction::Hsd],
        bots: vec![
            BotOutcome { side: 0, vt_type: 7, kills: 2, losses: 1, bases: 1 },
            BotOutcome { side: 1, vt_type: 0, kills: 0, losses: 3, bases: 0 },
        ],
    }
}

#[test]
fn frame_round_trip_and_layout() {
    let f = encode(FrameType::SideCountsReq, 0xA1B2_C3D4, &[]);
    assert_eq!(f, b"SBXF\x01\x03\xA1\xB2\xC3\xD4\x00\x00");
    let f = encode(FrameType::BotResultAck, 7, &[1]);
    let (frame, used) = decode(&f).unwrap().unwrap();
    assert_eq!(used, f.len());
    assert_eq!(frame, Frame { version: 1, kind: FrameType::BotResultAck, request_id: 7, payload: vec![1] });
    // W852: version 2 frames have the same header with version byte 2.
    let f2 = encode_version(VERSION_2, FrameType::BotResultAck, 7, &[1]);
    assert_eq!(&f2[..5], b"SBXF");
    assert_eq!(decode(&f2).unwrap().unwrap().0, Frame { version: 2, kind: FrameType::BotResultAck, request_id: 7, payload: vec![1] });
    // Incomplete header / payload.
    assert_eq!(decode(&f[..11]), Ok(None));
    assert_eq!(decode(&f[..12]), Ok(None));
}

#[test]
fn header_checks() {
    let good = encode(FrameType::BotPlanReq, 1, &[0; 4]);
    let mut b = good.clone();
    b[0] = b'X';
    assert_eq!(decode(&b), Err(FrameError::BadMagic));
    for v in [0u8, 3, 0xFF] {
        let mut b = good.clone();
        b[4] = v;
        assert_eq!(decode(&b), Err(FrameError::BadVersion), "version {v}");
    }
    let mut b = good.clone();
    b[4] = 2;
    assert!(decode(&b).unwrap().is_some(), "version 2 (W852) is read");
    for t in [0u8, 0x06, 0x7F, 0x80, 0x86, 0xFE] { // W911: 0x04/0x84 = lobby_key, W924: 0x05/0x85 = item_roll
        let mut b = good.clone();
        b[5] = t;
        assert_eq!(decode(&b), Err(FrameError::UnknownType), "type {t:#04x}");
    }
    // Length above the limit is refused on the header alone (no payload
    // needed, nothing allocated).
    let mut b = good[..HEADER_LEN].to_vec();
    b[10..12].copy_from_slice(&((MAX_PAYLOAD + 1) as u16).to_be_bytes());
    assert_eq!(decode(&b), Err(FrameError::TooLong));
    b[10..12].copy_from_slice(&u16::MAX.to_be_bytes());
    assert_eq!(decode(&b), Err(FrameError::TooLong));
}

#[tokio::test]
async fn read_frame_refuses_before_reading_the_payload() {
    // A header announcing 65535 bytes followed by nothing: refused at once,
    // not after waiting for (or allocating) the payload.
    let mut h = encode(FrameType::BotResult, 1, &[])[..HEADER_LEN].to_vec();
    h[10..12].copy_from_slice(&u16::MAX.to_be_bytes());
    let mut r = &h[..];
    assert_eq!(read_frame(&mut r).await, Err(ReadError::Frame(FrameError::TooLong)));
    let f = encode(FrameType::BotResult, 9, &[1, 2, 3]);
    let mut r = &f[..f.len() - 1];
    assert_eq!(read_frame(&mut r).await, Err(ReadError::Io));
    let mut r = &f[..];
    assert_eq!(read_frame(&mut r).await.unwrap().payload, vec![1, 2, 3]);
}

#[test]
fn not_mistakable_for_the_original_protocol() {
    // An extension frame on an original-protocol connection: the server's
    // codec refuses it (length 0x4253 > 0x1400 and no such command).
    for kind in [FrameType::BotPlanReq, FrameType::BotResult, FrameType::SideCountsReq] {
        let mut buf = BytesMut::from(&encode(kind, 0, &[])[..]);
        assert!(CampaignCodec.decode(&mut buf).is_err(), "{kind:?}");
    }
    let len = u16::from_le_bytes([MAGIC[0], MAGIC[1]]) as usize;
    assert!(len > 0x1400, "the game's frame check (loccamp_frame) refuses it too");
    // An original frame (Pong 0x2010) on an extension connection.
    assert_eq!(decode(&[0, 0, 0x10, 0x20, 0, 0, 0, 0, 0, 0, 0, 0]), Err(FrameError::BadMagic));
}

#[test]
fn bot_plan_request_round_trip_and_rules() {
    let r = lobby();
    let p = encode_bot_plan_req(&r);
    assert_eq!(p.len(), 4 + 3 + 6 + 3);
    assert_eq!(parse_bot_plan_req(&p), Some(r.clone()));
    // Trailing byte, truncation.
    let mut t = p.clone();
    t.push(0);
    assert_eq!(parse_bot_plan_req(&t), None);
    for n in 0..p.len() {
        assert_eq!(parse_bot_plan_req(&p[..n]), None, "truncated at {n}");
    }
    let bad = |f: &dyn Fn(&mut BotPlanRequest)| {
        let mut x = lobby();
        f(&mut x);
        parse_bot_plan_req(&encode_bot_plan_req(&x))
    };
    assert_eq!(bad(&|x| x.sides[1].faction = SideFaction::Prf), None, "same faction twice");
    assert_eq!(bad(&|x| x.sides[0].bot_slots = 5), None, "1 human + 5 bots > 5");
    assert_eq!(bad(&|x| x.sides[0].humans[0].vt_type = 32), None, "VT type");
    assert_eq!(bad(&|x| x.sides[0].humans[0].vt_type = 4), None, "VT type 4 is not playable");
    assert!(bad(&|x| x.sides[0].humans[0].account = 0).is_some(), "account 0 = unknown human");
    assert!(
        bad(&|x| {
            x.sides[0].humans.push(PlanHuman { account: 0, vt_type: 2 });
            x.sides[1].humans.push(PlanHuman { account: 0, vt_type: 3 });
        })
        .is_some(),
        "several unknown humans"
    );
    assert_eq!(
        bad(&|x| x.sides[1].humans.push(PlanHuman { account: 13_500_001, vt_type: 1 })),
        None,
        "same account on both sides"
    );
    assert_eq!(bad(&|x| x.sides[0].humans.clear()), None, "no human at all");
    // Reserved byte, faction bytes 0/4 (none/JAR), count above 5.
    let mut b = p.clone();
    b[3] = 1;
    assert_eq!(parse_bot_plan_req(&b), None);
    for f in [0u8, 4, 5, 255] {
        let mut b = p.clone();
        b[4] = f;
        assert_eq!(parse_bot_plan_req(&b), None, "faction {f}");
    }
    let mut b = p.clone();
    b[6] = 6;
    assert_eq!(parse_bot_plan_req(&b), None, "6 humans");
}

#[test]
fn bot_plan_response_round_trip_and_match() {
    let req = lobby();
    let plan = BotPlan {
        plan_id: 42,
        table_version: 3,
        sides: [
            PlanSide { faction: Some(SideFaction::Prf), power: 120, bot_vts: vec![7, 18] },
            PlanSide { faction: Some(SideFaction::Hsd), power: 300, bot_vts: vec![0, 0, 1] },
        ],
    };
    assert!(plan_matches(&plan, &req));
    // W852: version 2 carries the faction of each side before its power.
    let p = encode_bot_plan_resp(&plan, VERSION_2);
    assert_eq!(&p[10..13], &[2, 0, 120], "side 0: PRF, power 120");
    assert_eq!(parse_bot_plan_resp(&p, VERSION_2), Some(plan.clone()));
    // Version 1 keeps the layout of W824 (old clients): no faction.
    let p1 = encode_bot_plan_resp(&plan, VERSION);
    assert_eq!(p1.len() + 2, p.len());
    assert_eq!(&p1[10..12], &[0, 120]);
    let mut no_faction = plan.clone();
    no_faction.sides.iter_mut().for_each(|s| s.faction = None);
    assert_eq!(parse_bot_plan_resp(&p1, VERSION), Some(no_faction));
    assert_eq!(parse_bot_plan_resp(&p1, VERSION_2), None, "a version 1 payload is not a version 2 one");
    let mut bad = p.clone();
    bad[10] = 4;
    assert_eq!(parse_bot_plan_resp(&bad, VERSION_2), None, "unknown faction");
    let mut x = plan.clone();
    x.sides.swap(0, 1);
    x.sides[0].bot_vts = vec![7, 18];
    x.sides[1].bot_vts = vec![0, 0, 1];
    assert!(!plan_matches(&x, &req), "factions of the sides swapped");
    let mut x = plan.clone();
    x.sides[1].bot_vts.pop();
    assert!(!plan_matches(&x, &req), "fewer VTs than bot places");
    let mut x = plan.clone();
    x.sides[0].power = 301;
    assert!(!plan_matches(&x, &req));
    assert_eq!(parse_bot_plan_resp(&encode_bot_plan_resp(&x, VERSION_2), VERSION_2), None, "power above 300");
    let mut x = plan.clone();
    x.plan_id = 0;
    assert!(!plan_matches(&x, &req));
    assert_eq!(parse_bot_plan_resp(&encode_bot_plan_resp(&x, VERSION_2), VERSION_2), None, "plan id 0");
    let mut x = plan.clone();
    x.sides[0].bot_vts[0] = 40;
    assert_eq!(parse_bot_plan_resp(&encode_bot_plan_resp(&x, VERSION_2), VERSION_2), None);
}

#[test]
fn bot_result_round_trip_and_rules() {
    let r = result();
    let p = encode_bot_result(&r);
    assert_eq!(p.len(), 16 + 2 * 8);
    assert_eq!(parse_bot_result(&p), Some(r.clone()));
    let bad = |f: &dyn Fn(&mut BotResultReport)| {
        let mut x = result();
        f(&mut x);
        parse_bot_result(&encode_bot_result(&x))
    };
    assert_eq!(bad(&|x| x.fallback = true), None, "fallback needs plan id 0");
    assert_eq!(bad(&|x| x.plan_id = 0), None, "plan id 0 needs the fallback flag");
    assert!(bad(&|x| {
        x.plan_id = 0;
        x.fallback = true;
    })
    .is_some());
    assert_eq!(bad(&|x| x.bots[0].kills = MAX_BOT_KILLS + 1), None);
    assert_eq!(bad(&|x| x.bots[0].losses = MAX_BOT_LOSSES + 1), None);
    assert_eq!(bad(&|x| x.bots[0].bases = MAX_BOT_BASES + 1), None);
    assert_eq!(bad(&|x| x.bots[0].side = 2), None);
    assert_eq!(bad(&|x| x.factions[1] = SideFaction::Prf), None);
    assert_eq!(bad(&|x| x.bots = vec![x.bots[0]; 6]), None, "6 bots on one side");
    let mut b = p.clone();
    b[8] = 2;
    assert_eq!(parse_bot_result(&b), None, "unknown flag");
    let mut b = p.clone();
    b[9] = 3;
    assert_eq!(parse_bot_result(&b), None, "winner");
    let mut b = p.clone();
    b[15] = 10;
    assert_eq!(parse_bot_result(&b), None, "10 bots");
}

/// The same bytes as the client's self test (`w824_campext_tests.h`).
#[test]
fn vectors_shared_with_the_client() {
    assert_eq!(encode_bot_plan_req(&lobby()), [0, 6, 2, 0, 2, 2, 1, 0x00, 0xCD, 0xFE, 0x61, 0, 18, 1, 3, 0]);
    assert_eq!(
        encode_bot_result(&result()),
        [1, 2, 3, 4, 5, 6, 7, 8, 0, 2, 0, 6, 2, 2, 1, 2, 0, 0, 7, 0, 2, 0, 1, 1, 1, 0, 0, 0, 0, 0, 3, 0]
    );
}

#[test]
fn side_counts_round_trip() {
    let c = SideCounts {
        season: 2,
        round: 1,
        turn: 8,
        sides: [
            SideActivity { recent: 1, today: 4, turn: 9 },
            SideActivity { recent: 0, today: 2, turn: 7 },
            SideActivity { recent: 3, today: 3, turn: 3 },
        ],
    };
    let p = encode_side_counts(&c);
    assert_eq!(p.len(), 24);
    assert_eq!(parse_side_counts(&p), Some(c));
    assert_eq!(parse_side_counts(&p[..23]), None);
}

/// Deterministic xorshift for the fuzz tests.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Fuzz: random bytes and mutations of valid frames through every decoder.
/// Nothing may panic; whatever parses must encode back to the same bytes
/// (the parsers accept exactly one encoding) and satisfy the bounds.
#[test]
fn fuzz_frames_and_payloads() {
    let mut rng = Rng(0x5eed_0824_0000_0001);
    let seeds: Vec<Vec<u8>> = vec![
        encode(FrameType::BotPlanReq, 1, &encode_bot_plan_req(&lobby())),
        encode(FrameType::BotResult, 2, &encode_bot_result(&result())),
        encode(FrameType::SideCountsReq, 3, &[]),
        encode(FrameType::BotPlanResp, 4, &encode_bot_plan_resp(&BotPlan {
            plan_id: 9,
            table_version: 1,
            sides: [
                PlanSide { faction: None, power: 100, bot_vts: vec![7, 7] },
                PlanSide { faction: None, power: 100, bot_vts: vec![0, 0, 0] },
            ],
        }, VERSION)),
        encode_version(VERSION_2, FrameType::BotPlanResp, 5, &encode_bot_plan_resp(&BotPlan {
            plan_id: 9,
            table_version: 1,
            sides: [
                PlanSide { faction: Some(SideFaction::Prf), power: 100, bot_vts: vec![7, 7] },
                PlanSide { faction: Some(SideFaction::Hsd), power: 100, bot_vts: vec![0, 0, 0] },
            ],
        }, VERSION_2)),
    ];
    let (mut parsed, mut frames) = (0u32, 0u32);
    for i in 0..200_000u32 {
        let mut b = if i % 4 == 0 {
            (0..rng.below(64)).map(|_| rng.next() as u8).collect::<Vec<u8>>()
        } else {
            let mut b = seeds[rng.below(seeds.len())].clone();
            for _ in 0..1 + rng.below(4) {
                match rng.below(4) {
                    0 if !b.is_empty() => {
                        let k = rng.below(b.len());
                        b[k] = rng.next() as u8;
                    }
                    1 if !b.is_empty() => {
                        let k = rng.below(b.len());
                        b[k] ^= 1 << rng.below(8);
                    }
                    2 => b.truncate(rng.below(b.len() + 1)),
                    _ => b.push(rng.next() as u8),
                }
            }
            b
        };
        if let Ok(Some((f, used))) = decode(&b) {
            frames += 1;
            assert!(used <= b.len() && f.payload.len() <= MAX_PAYLOAD);
            assert_eq!(encode_version(f.version, f.kind, f.request_id, &f.payload), b[..used].to_vec());
            b = f.payload;
        } else if i % 2 == 0 {
            b = b.get(HEADER_LEN..).map(<[u8]>::to_vec).unwrap_or_default();
        }
        if let Some(r) = parse_bot_plan_req(&b) {
            parsed += 1;
            assert_eq!(encode_bot_plan_req(&r), b);
            assert!(r.sides.iter().all(|s| s.humans.len() + s.bot_slots as usize <= SIDE_CAP));
        }
        if let Some(r) = parse_bot_result(&b) {
            parsed += 1;
            assert_eq!(encode_bot_result(&r), b);
            assert!(r.bots.len() <= MAX_BOTS);
        }
        for v in [VERSION, VERSION_2] {
            if let Some(p) = parse_bot_plan_resp(&b, v) {
                parsed += 1;
                assert_eq!(encode_bot_plan_resp(&p, v), b);
                assert!(p.sides.iter().all(|s| s.power <= MAX_POWER && s.bot_vts.len() <= SIDE_CAP));
                assert!(p.sides.iter().all(|s| s.faction.is_some() == (v == VERSION_2)));
            }
        }
        if let Some(c) = parse_side_counts(&b) {
            parsed += 1;
            assert_eq!(encode_side_counts(&c), b);
        }
    }
    // The mutations must reach both the accepting and the refusing paths.
    assert!(frames > 10_000 && parsed > 1_000, "frames {frames}, parsed {parsed}");
}

#[tokio::test]
async fn fuzz_read_frame_on_streams() {
    let mut rng = Rng(0xC0FF_EE00_1234_5678);
    for _ in 0..20_000 {
        let mut b = encode(FrameType::BotResult, rng.next() as u32, &encode_bot_result(&result()));
        let k = rng.below(b.len());
        b[k] = rng.next() as u8;
        b.truncate(rng.below(b.len() + 1));
        let mut r = &b[..];
        if let Ok(f) = read_frame(&mut r).await {
            assert!(f.payload.len() <= MAX_PAYLOAD);
        }
    }
}

/// W924 (K22): `item_roll` (request = the lobby key's layout) and its answer.
#[test]
fn w924_item_roll_frames() {
    assert_eq!(FrameType::from_u8(0x05), Some(FrameType::ItemRoll));
    assert_eq!(FrameType::from_u8(0x85), Some(FrameType::ItemRollResp));
    assert!(FrameType::ItemRoll.is_request());
    assert!(!FrameType::ItemRollResp.is_request(), "a client never sends the answer");
    // Request: 16 bytes, not all zero.
    assert!(parse_lobby_key(&[7u8; 16]).is_some());
    assert!(parse_lobby_key(&[0u8; 16]).is_none());
    assert!(parse_lobby_key(&[7u8; 17]).is_none());
    // Answer: hit, item (BE), tier.
    assert_eq!(encode_item_roll_resp(Some(0x1D), 9), vec![1, 0x00, 0x1D, 9]);
    assert_eq!(encode_item_roll_resp(None, 3), vec![0, 0xFF, 0xFF, 3]);
    assert_eq!(parse_item_roll_resp(&[1, 0, 0x1D, 9]), Some((Some(0x1D), 9)));
    assert_eq!(parse_item_roll_resp(&[0, 0xFF, 0xFF, 3]), Some((None, 3)));
    for bad in [&[1u8, 0, 30, 1][..], &[1, 0xFF, 0xFF, 1], &[0, 0, 1, 1], &[2, 0, 1, 1], &[1, 0, 1], &[1, 0, 1, 1, 0]] {
        assert_eq!(parse_item_roll_resp(bad), None, "{bad:?}");
    }
    use crate::core_api::ext::ItemRollOutcome as O;
    assert_eq!(item_roll_answer(O::Rolled { item: Some(4), tier: 2 }), Ok(vec![1, 0, 4, 2]));
    assert_eq!(item_roll_answer(O::Unavailable), Err(ErrorCode::Unavailable));
    assert_eq!(item_roll_answer(O::Refused("not_claimed")), Err(ErrorCode::Refused));
    assert_eq!(item_roll_answer(O::Refused("open_roll")), Err(ErrorCode::Refused));
    // A whole frame round trip.
    let b = encode(FrameType::ItemRoll, 42, &[9u8; 16]);
    let (f, _) = decode(&b).unwrap().unwrap();
    assert_eq!((f.kind, f.request_id, f.payload.len()), (FrameType::ItemRoll, 42, 16));
}
