pub mod rx;
pub mod tx;

use crate::{
    CampaignConfig,
    client::{Client, ClientError, Faction, Language},
    get_config, get_pool,
};
use futures::future::join_all;
use sqlx::{self, Postgres, QueryBuilder};
use std::{
    array,
    collections::HashMap,
    ffi::CStr,
    fmt,
    sync::LazyLock,
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::Mutex,
    time::timeout,
};
use tx::TxCommand;
use uuid::Uuid;

pub struct CampaignCodec;

#[derive(Error, Debug)]
pub enum CampaignCodecError {
    #[error("Invalid header")]
    InvalidHeader,

    #[error("Invalid faction id: {0}")]
    InvalidFaction(u8),

    #[error("Invalid language id: {0}")]
    InvalidLanguage(u8),

    #[error("Invalid category id: {0}")]
    InvalidCategory(u8),

    #[error("Pilot data length was wrong: {0}")]
    InvalidPilotDataLength(usize),

    #[error("War Tide does not sum to 100: HSD {0}, PRF {1}, RB {2}")]
    InvalidWarTide(u8, u8, u8),

    #[error("Ranks must either be 0, 1, or 2: HSD {0}, PRF {1}, RB {2}")]
    InvalidRanks(u8, u8, u8),

    #[error("MOTD is too long: {0}")]
    InvalidMOTD(usize),

    #[error("Name is invalid. length: {0}, is_ascii: {1}")]
    InvalidName(usize, bool),

    #[error("Invalid VT List. length: {0}")]
    InvalidListSize(usize),

    #[error("Not enough data in payload")]
    InsufficientData(#[from] bytes::TryGetError),

    #[error("UTF-8 error occured")]
    Utf8(#[from] std::str::Utf8Error),

    #[error("Disk I/O error occurred")]
    Io(#[from] std::io::Error),
}

const NAME_CSTR_LEN: usize = 16;

const PILOT_DATA_NAME_OFFSET: usize = 40;
pub const PILOT_DATA_LENGTH: u16 = 1816;
pub(crate) type PilotData = [u8; PILOT_DATA_LENGTH as usize];

pub fn pilot_data_decode_name(data: &PilotData) -> Result<String, CampaignCodecError> {
    let mut name_bytes = [0u8; NAME_CSTR_LEN + 1];
    name_bytes[0..NAME_CSTR_LEN]
        .copy_from_slice(&data[PILOT_DATA_NAME_OFFSET..PILOT_DATA_NAME_OFFSET + NAME_CSTR_LEN]);
    let name_str = CStr::from_bytes_until_nul(&name_bytes)
        .expect("Missing null byte")
        .to_str()?;
    return Ok(name_str.to_owned());
}

pub fn pilot_data_from_slice(data: &[u8]) -> Result<PilotData, CampaignCodecError> {
    data.try_into()
        .map_err(|_| CampaignCodecError::InvalidPilotDataLength(data.len()))
}

pub type VTID = u16;

pub struct VTEntry {
    id: VTID,
    serial: u32,
}

impl VTEntry {
    pub fn new(id: VTID, serial: u32) -> Self {
        VTEntry { id, serial }
    }

    /// VT type (shop type).
    pub fn id(&self) -> VTID {
        self.id
    }

    pub fn serial(&self) -> u32 {
        self.serial
    }
}

pub type VTEntryList = Vec<VTEntry>;

pub type VTIDList = Vec<VTID>;

pub struct ShopEntry {
    id: VTID,
    limit: u32,
    cost: u16,
}

pub type ShopEntryList = Vec<ShopEntry>;

pub enum RankCategory {
    None = 0,
    WeaponAccuracy = 1, // Awarded
    KillCount = 2,
    KillPoints = 3, // Awarded
    DeathCount = 4,
    MissionVictories = 5, // Awarded
    BaseCaptures = 6,     // Awarded
    CaptureCount = 7,
    Tippings = 8, // Number of times fallen over
}

impl fmt::Display for RankCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::WeaponAccuracy => "WeaponAccuracy",
            Self::KillCount => "KillCount",
            Self::KillPoints => "KillPoints",
            Self::DeathCount => "DeathCount",
            Self::MissionVictories => "MissionVictories",
            Self::BaseCaptures => "BaseCaptures",
            Self::CaptureCount => "CaptureCount",
            Self::Tippings => "Tippings",
        })
    }
}

impl RankCategory {
    fn query_sum_clause(&self) -> &'static str {
        match self {
            Self::None => "",

            Self::WeaponAccuracy => "(SUM(stat1) * 1000) as scoreNum, SUM(stat2) as scoreDiv",
            Self::KillPoints => "SUM(stat4) as scoreNum, 1 as scoreDiv",
            Self::MissionVictories => "(SUM(stat6) * 1000) as scoreNum, SUM(stat7) as scoreDiv",
            Self::BaseCaptures => "SUM(stat8) as scoreNum, 1 as scoreDiv",

            Self::KillCount => "SUM(stat3) as scoreNum, 1 as scoreDiv",
            Self::DeathCount => "SUM(stat5) as scoreNum, 1 as scoreDiv",
            Self::CaptureCount => "SUM(stat9) as scoreNum, 1 as scoreDiv",
            Self::Tippings => "SUM(stat10) as scoreNum, 1 as scoreDiv",
        }
    }

    fn query_where_clause(&self, is_turn: bool) -> &'static str {
        match self {
            Self::None => "",

            Self::WeaponAccuracy => {
                if is_turn {
                    "scoreDiv >= 50"
                } else {
                    "scoreDiv >= 200"
                }
            }
            Self::MissionVictories => {
                if is_turn {
                    "scoreDiv >= 5"
                } else {
                    "scoreDiv >= 20"
                }
            }

            Self::KillPoints
            | Self::BaseCaptures
            | Self::KillCount
            | Self::DeathCount
            | Self::CaptureCount
            | Self::Tippings => "scoreNum > 0",
        }
    }
}

pub struct RankEntry {
    rank: u32,
    pilot_name: String,
    xlive_name: String,
    score: u32,
}

pub type RankEntryList = Vec<RankEntry>;

pub struct AwardEntry {
    round: u16,
    turn: u16,
    id: VTID,
    faction: Faction,
}

pub type AwardEntryList = Vec<AwardEntry>;

pub struct AwardRankEntry {
    category: RankCategory,
    rank: u32,
}

pub type AwardRankEntryList = Vec<AwardRankEntry>;

const TURNS_PER_ROUND: u16 = 8;
const RB_START_TURN: u16 = 3;
const MAP_COUNT: usize = 24;

type CommandResult = Result<TxCommand, ClientError>;

// War Management
pub async fn turn_days(_client: &mut Client) -> CommandResult {
    //let pg = get_pool();

    // Recover sortied VTs from a disconnected match
    /*
    sqlx::query("UPDATE garage SET sortied = false WHERE xuid = $1")
        .bind(client.xuid)
        .execute(pg)
        .await?;
    */

    let cfg = get_config();

    Ok(TxCommand::TurnDays {
        days: cfg.turn_days,
    })
}

#[derive(sqlx::FromRow)]
struct RoundTurnTime {
    round: i16,
    turn: i16,
    remaining: i32,
}

pub async fn campaign_period(_client: &mut Client) -> CommandResult {
    let pg = get_pool();

    let round_turn_time: RoundTurnTime = sqlx::query_as("SELECT round, turn, EXTRACT(epoch FROM (period - now()))::int AS remaining FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(pg).await?;

    if round_turn_time.round < 0 {
        return Err(ClientError::Runtime("campaign_period.round < 0".to_owned()));
    }

    if round_turn_time.turn < 0 {
        return Err(ClientError::Runtime("campaign_period.turn < 0".to_owned()));
    }

    if round_turn_time.remaining < 0 {
        return Err(ClientError::Runtime(
            "campaign_period.remaining < 0".to_owned(),
        ));
    }

    let cfg = get_config();
    let turn_seconds = Duration::from_hours(cfg.turn_days as u64 * 24);

    // Add the remaining seconds in the current turn to the number of seconds left in all remaining turns
    let seconds = round_turn_time.remaining
        + (TURNS_PER_ROUND as i32 - round_turn_time.turn as i32) * turn_seconds.as_secs() as i32;

    Ok(TxCommand::CampaignPeriod {
        round: round_turn_time.round as u16,
        turn: round_turn_time.turn as u16,
        seconds,
    })
}

#[derive(sqlx::FromRow, Default)]
struct WarTide {
    hsd: i32,
    prf: i32,
    rb: i32,
}

fn war_tide_as_wins(war_tides: &[WarTide]) -> WarTide {
    let mut wins = WarTide {
        hsd: 0,
        prf: 0,
        rb: 0,
    };

    for tide in war_tides.iter() {
        if tide.hsd > tide.prf && tide.hsd > tide.rb {
            wins.hsd += 1;
        } else if tide.prf > tide.hsd && tide.prf > tide.rb {
            wins.prf += 1;
        } else if tide.rb > tide.prf && tide.rb > tide.hsd {
            wins.rb += 1;
        }
    }
    wins
}

pub async fn war_tide(_client: &mut Client, round: u16, turn: u16, map: u8) -> CommandResult {
    let pg = get_pool();

    let map_id = map as i16 + (turn as i16 - 1) * 3;

    let war_tide: WarTide =
        match sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1 AND map = $2")
            .bind(round as i16)
            .bind(map_id)
            .fetch_one(pg)
            .await
        {
            Ok(wt) => wt,
            Err(sqlx::Error::RowNotFound) => WarTide::default(),
            err => err?,
        };

    // Give each faction some starting points so that early victories dont skew the pie-chart
    const STARTING_POINTS: f64 = 300.0;

    let hsd_points = war_tide.hsd as f64 + STARTING_POINTS;
    let prf_points = war_tide.prf as f64 + STARTING_POINTS;
    let rb_points = if turn >= RB_START_TURN {
        war_tide.rb as f64 + STARTING_POINTS
    } else {
        0.0
    };

    let total_points = hsd_points + prf_points + rb_points;

    let hsd = (100.0 * hsd_points / total_points) as u8;
    let prf = (100.0 * prf_points / total_points) as u8;
    let rb = (100.0 * rb_points / total_points) as u8;

    let error_percent = 100 - (hsd + prf + rb);

    Ok(TxCommand::WarTide {
        status: 0,
        hsd: hsd + error_percent,
        prf,
        rb,
    })
}

pub async fn war_influence(_client: &mut Client, round: u16, turn: u16) -> CommandResult {
    let pg = get_pool();

    let war_tides: Vec<WarTide> = if round > 0 {
        sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1").bind(round as i16)
    } else {
        sqlx::query_as(
            "SELECT hsd, prf, rb FROM wartide WHERE round IN (SELECT MAX(round) FROM wartide)",
        )
    }
    .fetch_all(pg)
    .await?;

    let wins = war_tide_as_wins(&war_tides);

    let mut hsd_wins = wins.hsd as f64;
    let mut prf_wins = wins.prf as f64;
    let mut rb_wins = wins.rb as f64;

    let played_map_count = war_tides.iter().count();

    let mut unplayed = if played_map_count < MAP_COUNT {
        (MAP_COUNT - played_map_count) as f64
    } else {
        0.0
    };

    if turn >= RB_START_TURN {
        unplayed /= 3.0;
        hsd_wins += unplayed;
        prf_wins += unplayed;
        rb_wins += unplayed;
    } else {
        unplayed /= 2.0;
        hsd_wins += unplayed;
        prf_wins += unplayed;
    }

    let total_wins = hsd_wins + prf_wins + rb_wins;

    let hsd = (100.0 * hsd_wins / total_wins) as u8;
    let prf = (100.0 * prf_wins / total_wins) as u8;
    let rb = (100.0 * rb_wins / total_wins) as u8;

    let error_percent = 100 - (hsd + prf + rb);

    Ok(TxCommand::WarInfluence {
        status: 0,
        hsd: hsd + error_percent,
        prf,
        rb,
    })
}

pub async fn round_points(_client: &mut Client, round: u16) -> CommandResult {
    let pg = get_pool();

    let war_tides: Vec<WarTide> =
        sqlx::query_as("SELECT hsd, prf, rb FROM wartide WHERE round = $1")
            .bind(round as i16)
            .fetch_all(pg)
            .await?;

    let wins = war_tide_as_wins(&war_tides);

    // Ranks, 0 = 1st, 1 = 2nd, 2 = 3rd, all other values invalid
    let mut hsd = 2;
    let mut prf = 2;
    let mut rb = 2;

    if wins.hsd >= wins.prf {
        hsd -= 1;
    }
    if wins.hsd >= wins.rb {
        hsd -= 1;
    }

    if wins.prf >= wins.hsd {
        prf -= 1;
    }
    if wins.prf >= wins.rb {
        prf -= 1;
    }

    if wins.rb >= wins.hsd {
        rb -= 1;
    }
    if wins.rb >= wins.prf {
        rb -= 1;
    }

    let cfg = get_config();

    Ok(TxCommand::RoundPoints {
        status: 0,
        points: cfg.round_end_points,
        hsd,
        prf,
        rb,
    })
}

// Mission Management
pub async fn analyze(_client: &mut Client, _data: [u32; 10]) -> CommandResult {
    Ok(TxCommand::Analyze)
}

pub async fn add_user_point(
    client: &mut Client,
    round: u16,
    turn: u16,
    map: u8,
    points: [u32; 10],
) -> CommandResult {
    if matches!(client.faction, Faction::None) {
        return Err(ClientError::Runtime(
            "add_user_point.faction is invalid".to_owned(),
        ));
    }

    let pg = get_pool();

    let mut query = sqlx::query("
        INSERT INTO leaderboard (xuid, faction, round, turn, \"map\", stat1, stat2, stat3, stat4, stat5, stat6, stat7, stat8, stat9, stat10)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        ON CONFLICT (xuid, faction, round, turn, \"map\") DO UPDATE SET
            stat1 = leaderboard.stat1 + excluded.stat1, stat2 = leaderboard.stat2 + excluded.stat2,
            stat3 = leaderboard.stat3 + excluded.stat3, stat4 = leaderboard.stat4 + excluded.stat4,
            stat5 = leaderboard.stat5 + excluded.stat5, stat6 = leaderboard.stat6 + excluded.stat6,
            stat7 = leaderboard.stat7 + excluded.stat7, stat8 = leaderboard.stat8 + excluded.stat8,
            stat9 = leaderboard.stat9 + excluded.stat9, stat10 = leaderboard.stat10 + excluded.stat10
        ").bind(client.xuid).bind(client.faction).bind(round as i16).bind(turn as i16).bind(map as i16);

    for p in points {
        query = query.bind(p as i64)
    }

    query.execute(pg).await?;

    Ok(TxCommand::AddUserPoint { status: 0 })
}

pub async fn add_mission_point(
    _client: &mut Client,
    round: u16,
    turn: u16,
    map: u8,
    points: u32,
    faction: Faction,
) -> CommandResult {
    let pg = get_pool();

    let map_id = map as i16 + (turn as i16 - 1) * 3;

    let query = match faction {
        Faction::Hsd => sqlx::query(
            "INSERT INTO wartide (round, \"map\", hsd) VALUES ($1, $2, $3) ON CONFLICT (round, \"map\") DO UPDATE SET hsd = wartide.hsd + excluded.hsd",
        ),
        Faction::Prf => sqlx::query(
            "INSERT INTO wartide (round, \"map\", prf) VALUES ($1, $2, $3) ON CONFLICT (round, \"map\") DO UPDATE SET prf = wartide.prf + excluded.prf",
        ),
        Faction::Rb => sqlx::query(
            "INSERT INTO wartide (round, \"map\", rb) VALUES ($1, $2, $3) ON CONFLICT (round, \"map\") DO UPDATE SET rb = wartide.rb + excluded.rb",
        ),
        _ => {
            return Err(ClientError::Runtime(
                "add_user_point.faction is invalid".to_owned(),
            ));
        }
    };

    query
        .bind(round as i16)
        .bind(map_id)
        .bind(points as i64)
        .execute(pg)
        .await?;

    Ok(TxCommand::AddMissionPoint { status: 0 })
}

pub async fn free_message(client: &mut Client, language: Language) -> CommandResult {
    let pg = get_pool();

    sqlx::query("UPDATE accounts SET language = $2 WHERE xuid = $1")
        .bind(client.xuid)
        .bind(language)
        .execute(pg)
        .await?;

    client.language = Some(language);

    let cfg = get_config();

    let message = match language {
        Language::Ja => cfg.motd_ja.as_str(),
        Language::En => cfg.motd_en.as_str(),
    };

    Ok(TxCommand::FreeMessage {
        status: 0,
        message: message.to_owned(),
    })
}

pub async fn fixed_message(client: &mut Client) -> CommandResult {
    let pg = get_pool();

    let round_turn_time: RoundTurnTime = sqlx::query_as("SELECT round, turn, EXTRACT(epoch FROM (period - now()))::int AS remaining FROM settings ORDER BY round DESC, turn DESC LIMIT 1").fetch_one(pg).await?;

    if round_turn_time.round < 0 {
        return Err(ClientError::Runtime("fixed_message.round < 0".to_owned()));
    }

    if round_turn_time.turn < 0 {
        return Err(ClientError::Runtime("fixed_message.turn < 0".to_owned()));
    }

    let remaining = Duration::from_secs(
        u64::try_from(round_turn_time.remaining)
            .map_err(|_| ClientError::Runtime("fixed_message.remaining < 0".to_owned()))?,
    );

    #[derive(sqlx::FromRow)]
    struct AwardCount {
        count: i64,
    }

    let award_count: AwardCount = sqlx::query_as("SELECT COUNT(*) FROM awards WHERE xuid = $1")
        .bind(client.xuid)
        .fetch_one(pg)
        .await?;

    let cfg = get_config();

    let mut messages = Vec::new();

    if matches!(client.faction, Faction::None) {
        if round_turn_time.turn == 1 {
            messages.push(0); // A new round has begun, pick a faction
        } else {
            messages.push(8); // You can now transfer to another faction
        }
    }

    if round_turn_time.turn > 1 && remaining > Duration::from_hours((cfg.turn_days as u64 - 2) * 24)
    {
        messages.push(1); // A new turn has begun
    }

    if remaining < Duration::from_hours(2 * 24) {
        if round_turn_time.turn == 8 {
            if remaining < Duration::from_hours(24) {
                messages.push(4); // Round is over
            }
            messages.push(3); // Time remaining in round
        } else {
            messages.push(2); // Time remaining in turn
        }
    }

    if round_turn_time.turn == 3 {
        messages.push(7); // RB appears
    } else if round_turn_time.turn == 5 {
        messages.push(9); // Jar appears
    }

    if award_count.count > 0 {
        messages.push(10); // Awards can be claimed
    }

    Ok(TxCommand::FixedMessage {
        status: 0,
        messages,
    })
}

// Pilot Management
pub async fn get_user_info(client: &mut Client) -> CommandResult {
    let pg = get_pool();

    #[derive(sqlx::FromRow)]
    struct PilotDataRow {
        pilot: Option<Vec<u8>>,
    }

    let pilot_data_row: PilotDataRow = sqlx::query_as("SELECT pilot FROM accounts WHERE xuid = $1")
        .bind(client.xuid)
        .fetch_one(pg)
        .await?;

    if let Some(pilot_bytes) = pilot_data_row.pilot {
        let pilot_data = pilot_data_from_slice(&pilot_bytes)?;
        let pilot_name = pilot_data_decode_name(&pilot_data)?;

        Ok(TxCommand::GetUserInfo {
            status: 0,
            pilot_name,
            faction: client.faction,
            pilot_data,
        })
    } else {
        Ok(TxCommand::GetUserInfo {
            status: 2,
            pilot_name: String::new(),
            faction: Faction::None,
            pilot_data: [0; _],
        })
    }
}

pub async fn new_user_info(
    client: &mut Client,
    _pilot_name: String,
    xlive_name: String,
    faction: Faction,
    pilot_data: PilotData,
) -> CommandResult {
    let pg = get_pool();

    sqlx::query("UPDATE accounts SET xname = $2, faction = $3, pilot = $4 WHERE xuid = $1")
        .bind(client.xuid)
        .bind(xlive_name)
        .bind(faction)
        .bind(&pilot_data)
        .execute(pg)
        .await?;

    client.faction = faction;

    Ok(TxCommand::NewUserInfo { status: 0 })
}

pub async fn set_user_info(client: &mut Client, pilot_data: PilotData) -> CommandResult {
    let pg = get_pool();

    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1")
        .bind(client.xuid)
        .bind(&pilot_data)
        .execute(pg)
        .await?;

    Ok(TxCommand::SetUserInfo { status: 0 })
}

pub async fn del_user_info(client: &mut Client) -> CommandResult {
    let pg = get_pool();

    let mut transaction = pg.begin().await?;

    // Fork (W932 S2): the pilot's lock first, the order of every account change.
    crate::campaign_core::hangar::lock_pilot(&mut transaction, client.xuid).await?;

    sqlx::query("INSERT INTO graveyard (xuid, pilot, tod) SELECT xuid, pilot, NOW() FROM accounts WHERE xuid = $1")
        .bind(client.xuid)
        .execute(&mut *transaction)
        .await?;

    sqlx::query("UPDATE accounts SET faction = 'none', pilot = NULL WHERE xuid = $1")
        .bind(client.xuid)
        .execute(&mut *transaction)
        .await?;

    // Fork: no side any more, so no open trade offer of his holds (security review 13.12.2026, N1)
    if get_config().steelbound_rules.enabled {
        crate::campaign_core::trade_market::close_off_side(&mut transaction, client.xuid, chrono::Utc::now()).await?;
    }
    // Fork (W924 K22, W932 S2): his items, open rolls, drops and hand-overs
    // go in the same transaction.
    let items = &crate::campaign_core::checks::config().items;
    crate::campaign_core::items::pilot_deleted_in(&mut transaction, items, client.xuid, chrono::Utc::now()).await?;

    transaction.commit().await?;

    client.faction = Faction::None;

    Ok(TxCommand::DelUserInfo { status: 0 })
}

pub async fn set_user_faction(client: &mut Client, faction: Faction) -> CommandResult {
    let pg = get_pool();

    let mut transaction = pg.begin().await?;

    sqlx::query("UPDATE accounts SET faction = $2 WHERE xuid = $1")
        .bind(client.xuid)
        .bind(faction)
        .execute(&mut *transaction)
        .await?;

    // Fork: an open trade offer holds only on the offerer's current side (security review 13.12.2026, N1)
    if get_config().steelbound_rules.enabled {
        crate::campaign_core::trade_market::close_off_side(&mut transaction, client.xuid, chrono::Utc::now()).await?;
    }
    // Fork (W932 S1): a side change locks the item trade until the end of the next turn.
    let items = &crate::campaign_core::checks::config().items;
    crate::campaign_core::items::side_changed_in(&mut transaction, items, client.xuid, faction, chrono::Utc::now()).await?;

    transaction.commit().await?;

    client.faction = faction;

    // Return status is always 1 to kick the user out of Campaign so that their garage reloads correctly
    // Fork: status 0 (stay in the campaign) unless [campaign] transfer_in_place = false (campaign_core::faction_swap)
    let status = crate::campaign_core::faction_swap::transfer_status(get_config().faction_swap.transfer_in_place);
    Ok(TxCommand::SetUserFaction { status })
}

#[derive(sqlx::FromRow)]
struct GarageTypeSerial {
    #[sqlx(rename = "type")]
    id: i16,
    serial: i64,
}

use crate::campaign_core::hangar::VT_SLOTS;

/// W935 Nachtrag 2: do `add` more VTs fit into a pilot's VT list on a
/// side ([`VT_SLOTS`])? Takes the pilot's lock, so the answer holds until the
/// end of the caller's transaction.
async fn vt_slots_left(transaction: &mut sqlx::PgConnection, xuid: Uuid, faction: Faction, add: usize) -> Result<bool, sqlx::Error> {
    crate::campaign_core::hangar::lock_pilot(&mut *transaction, xuid).await?;
    vt_slots_free(transaction, xuid, faction, add).await
}

/// [`vt_slots_left`] without taking the lock (the caller holds it).
async fn vt_slots_free(transaction: &mut sqlx::PgConnection, xuid: Uuid, faction: Faction, add: usize) -> Result<bool, sqlx::Error> {
    let count = crate::campaign_core::hangar::vt_count(&mut *transaction, xuid, faction).await?;
    Ok(crate::campaign_core::hangar::slots_fit(count, u32::try_from(add).unwrap_or(u32::MAX)))
}

// Garage Management
pub async fn vt_owned(client: &mut Client) -> CommandResult {
    let pg = get_pool();

    // W935 Nachtrag 2: the game writes this list into the pilot record's
    // 60 VT slots without a bound; never send more (one more row is fetched
    // to notice and log a garage over the bound, data from before it).
    let mut garage_list: Vec<GarageTypeSerial> = sqlx::query_as(
        "SELECT type, serial FROM garage WHERE sortied = false AND faction = $2 AND xuid = $1 ORDER BY type, serial LIMIT $3",
    )
    .bind(client.xuid)
    .bind(client.faction)
    .bind(i64::from(VT_SLOTS) + 1)
    .fetch_all(pg)
    .await?;
    if garage_list.len() > VT_SLOTS as usize {
        garage_list.truncate(VT_SLOTS as usize);
        client.log(file!(), module_path!(), line!(), 4, format_args!("VtOwned: garage over {VT_SLOTS} VTs, list cut to {VT_SLOTS}"));
    }

    let vt_list: VTEntryList = garage_list
        .iter()
        .map(|vt| VTEntry {
            id: vt.id as u16,
            serial: vt.serial as u32,
        })
        .collect();

    Ok(TxCommand::VtOwned { status: 0, vt_list })
}

pub async fn vt_add(client: &mut Client, vt_list_in: VTIDList) -> CommandResult {
    vt_add_in(client, vt_list_in, false).await
}

/// [`vt_add`] for a caller that holds the pilot's lock
/// ([`crate::campaign_core::hangar::lock_pilot`]) in a transaction of its own
/// connection (`checks::add_vts`): the purchase runs on the server's pool, so
/// taking the lock again here would wait for that caller forever.
pub async fn vt_add_lock_held(client: &mut Client, vt_list_in: VTIDList) -> CommandResult {
    vt_add_in(client, vt_list_in, true).await
}

async fn vt_add_in(client: &mut Client, vt_list_in: VTIDList, lock_held: bool) -> CommandResult {
    if get_config().steelbound_rules.enabled {
        let mut c = get_pool().acquire().await?;
        let (status, bought) = crate::campaign_core::economy::buy(&mut c, client.xuid, client.faction, &vt_list_in).await?;
        let vt_list = bought.into_iter().map(|(id, serial)| VTEntry { id, serial }).collect();
        return Ok(TxCommand::VtAdd { status, vt_list });
    }

    let mut vt_add_counts: HashMap<VTID, u16> = HashMap::with_capacity(35);

    // Count the number of each VT type to add
    for &id in vt_list_in.iter() {
        *vt_add_counts.entry(id).or_insert(0) += 1;
    }

    let mut vt_list = Vec::new();

    let pg = get_pool();

    #[derive(sqlx::FromRow)]
    struct ShopSerialStock {
        #[sqlx(rename = "type")]
        id: i16,
        serial: i64,
        vtstock: Option<i16>,
    }

    let mut transaction = pg.begin().await?;

    // W935 Nachtrag 2: no more than VT_SLOTS VTs on the side (the pilot's
    // lock, here or held by the caller, keeps the count until the commit).
    // Refused whole with the purchase refusal status: the game restores its
    // pilot, nothing is lost.
    let fits = if lock_held {
        vt_slots_free(&mut transaction, client.xuid, client.faction, vt_list_in.len()).await?
    } else {
        vt_slots_left(&mut transaction, client.xuid, client.faction, vt_list_in.len()).await?
    };
    if !fits {
        transaction.rollback().await?;
        client.log(file!(), module_path!(), line!(), 4, format_args!("VtAdd refused (garage_full), {} asked", vt_list_in.len()));
        return Ok(TxCommand::VtAdd { status: crate::campaign_core::economy::VT_ADD_REFUSED, vt_list: Vec::new() });
    }

    // Fetch all relevant VT entries from the shop and lock them to prevent duplicate VTs from being created
    let mut shop_query_builder: QueryBuilder<Postgres> =
        QueryBuilder::new("SELECT \"type\", \"serial\", vtstock FROM shop WHERE \"type\" IN (");

    let mut shop_query_separated = shop_query_builder.separated(", ");
    for &id in vt_list_in.iter() {
        shop_query_separated.push_bind(id as i16);
    }
    shop_query_separated.push_unseparated(") FOR UPDATE");

    let shop_query = shop_query_builder.build_query_as::<ShopSerialStock>();
    let shop_serial_stocks = shop_query.fetch_all(&mut *transaction).await?;

    for serial_stocks in shop_serial_stocks.iter() {
        let count = vt_add_counts[&(serial_stocks.id as u16)];

        // Insufficient stock to complete this transaction
        if let Some(vtstock) = serial_stocks.vtstock
            && vtstock < count as i16
        {
            return Err(ClientError::Runtime(
                "vt_add insufficient vt stock".to_owned(),
            ));
        }

        // Update the serial number and the remaining VT stock in the shop
        // NULL (unlimited) stays NULL; GREATEST(NULL - n, 0) would be 0 in PostgreSQL
        sqlx::query("UPDATE shop SET \"serial\" = \"serial\" + $2, vtstock = vtstock - LEAST(vtstock, $3) WHERE type = $1").bind(serial_stocks.id).bind(count as i64).bind(count as i16).execute(&mut *transaction).await?;

        // Insert the new VTs into the garage
        for i in 0..count {
            let serial = serial_stocks.serial + i as i64;
            sqlx::query(
                "INSERT INTO garage (xuid, \"type\", \"serial\", faction) VALUES ($1, $2, $3, $4)",
            )
            .bind(client.xuid)
            .bind(serial_stocks.id)
            .bind(serial)
            .bind(client.faction)
            .execute(&mut *transaction)
            .await?;

            vt_list.push(VTEntry {
                id: serial_stocks.id as u16,
                serial: serial as u32,
            });
        }
    }

    transaction.commit().await?;

    Ok(TxCommand::VtAdd { status: 0, vt_list })
}

pub async fn vt_del(client: &mut Client, vt_list_in: VTEntryList) -> CommandResult {
    let pg = get_pool();

    if get_config().steelbound_rules.enabled {
        // Fork (W830, K09): a destroyed strong Gen 2 / Gen 3 comes back by Time of Death.
        let vts: Vec<(u16, u32)> = vt_list_in.iter().map(|vt| (vt.id, vt.serial)).collect();
        let mut c = pg.acquire().await?;
        crate::campaign_core::supply::vt_destroyed(&mut c, client.xuid, client.faction, &vts, chrono::Utc::now(), get_config().turn_minutes).await?;
        return Ok(TxCommand::VtDel { status: 0, vt_list: Vec::new() });
    }

    // Execute all queries in parallel. We want all of them to execute even if one fails
    let mut query_futures = Vec::with_capacity(vt_list_in.len());
    for vt in vt_list_in {
        query_futures.push(
        sqlx::query(
            "DELETE FROM garage WHERE xuid = $1 AND faction = $2 AND \"type\" = $3 AND \"serial\" = $4",
        ).bind(client.xuid).bind(client.faction).bind(vt.id as i16).bind(vt.serial as i64).execute(pg));
    }

    for query_result in join_all(query_futures).await {
        query_result?;
    }

    Ok(TxCommand::VtDel {
        status: 0,
        vt_list: Vec::new(),
    })
}

pub async fn vt_capture(
    client: &mut Client,
    pilot_name: String,
    vt_list_in: VTEntryList,
) -> CommandResult {
    let pg = get_pool();

    if get_config().steelbound_rules.enabled {
        // Fork (W830, K10): only what fits into the hangar; without place the VT is lost.
        let vts: Vec<(u16, u32)> = vt_list_in.iter().map(|vt| (vt.id, vt.serial)).collect();
        let mut c = pg.acquire().await?;
        let got = crate::campaign_core::hangar::capture(&mut c, client.xuid, client.faction, &vts, chrono::Utc::now(), get_config().turn_minutes).await?;
        let vt_list = got.into_iter().map(|(id, serial)| VTEntry { id, serial }).collect();
        return Ok(TxCommand::VtCapture { status: 0, pilot_name, vt_list });
    }

    // W935 Nachtrag 2: only as many as the VT list has slots left (one
    // transaction under the pilot's lock); the others stay with their owner
    // and are not in the answer (the game takes the answer's list, as with
    // the campaign rules' hangar).
    let mut transaction = pg.begin().await?;
    crate::campaign_core::hangar::lock_pilot(&mut transaction, client.xuid).await?;
    let count = crate::campaign_core::hangar::vt_count(&mut transaction, client.xuid, client.faction).await?;
    let free = VT_SLOTS.saturating_sub(count) as usize;
    let mut vt_list = vt_list_in;
    if vt_list.len() > free {
        client.log(file!(), module_path!(), line!(), 4, format_args!("VtCapture: garage_full, {} of {} captured", free, vt_list.len()));
        vt_list.truncate(free);
    }
    for vt in vt_list.iter() {
        sqlx::query(
            "
            INSERT INTO garage (\"type\", \"serial\", xuid, faction)
            VALUES ($3, $4, $1, $2)
            ON CONFLICT (\"type\", \"serial\")
            DO UPDATE SET sortied = false, faction = excluded.faction, xuid = excluded.xuid
            ",
        )
        .bind(client.xuid)
        .bind(client.faction)
        .bind(vt.id as i16)
        .bind(vt.serial as i64)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;

    Ok(TxCommand::VtCapture {
        status: 0,
        pilot_name,
        vt_list,
    })
}

pub async fn vt_sortie(client: &mut Client, vt_list_in: VTEntryList) -> CommandResult {
    let pg = get_pool();

    let mut transaction = pg.begin().await?;

    for vt in vt_list_in {
        sqlx::query(
            "UPDATE garage SET sortied = true WHERE xuid = $1 AND faction = $2 AND \"type\" = $3 AND serial = $4"
        )
        .bind(client.xuid)
        .bind(client.faction)
        .bind(vt.id as i16)
        .bind(vt.serial as i64)
        .execute(&mut *transaction).await?;
    }

    transaction.commit().await?;

    Ok(TxCommand::VtSortie { status: 0 })
}

pub async fn vt_return(client: &mut Client, vt_list_in: VTEntryList) -> CommandResult {
    let pg = get_pool();

    let mut transaction = pg.begin().await?;

    for vt in vt_list_in.iter() {
        sqlx::query(
            "UPDATE garage SET sortied = false WHERE xuid = $1 AND faction = $2 AND \"type\" = $3 AND serial = $4"
        )
        .bind(client.xuid)
        .bind(client.faction)
        .bind(vt.id as i16)
        .bind(vt.serial as i64)
        .execute(&mut *transaction).await?;
    }

    transaction.commit().await?;

    Ok(TxCommand::VtReturn {
        status: 0,
        vt_list: vt_list_in,
    })
}

// Shop
pub async fn shop_list(client: &mut Client) -> CommandResult {
    let pg = get_pool();

    if get_config().steelbound_rules.enabled {
        let mut c = pg.acquire().await?;
        let offer = crate::campaign_core::economy::shop_offer(&mut c, client.xuid, client.faction).await?;
        let shop_list = offer.into_iter().map(|(id, limit, cost)| ShopEntry { id, limit, cost }).collect();
        return Ok(TxCommand::ShopList { status: 0, shop_list });
    }

    #[derive(sqlx::FromRow)]
    struct ShopCostStock {
        #[sqlx(rename = "type")]
        id: i16,
        cost: i32,
        vtstock: Option<i16>,
    }

    let shop_cost_stocks: Vec<ShopCostStock> = sqlx::query_as("SELECT \"type\", \"cost\", vtstock FROM shop WHERE faction = $1 AND COALESCE(vtstock, 1) > 0 AND turn <= (SELECT turn FROM settings ORDER BY round DESC, turn DESC LIMIT 1)").bind(client.faction).fetch_all(pg).await?;

    let mut shop_list: ShopEntryList = Vec::with_capacity(shop_cost_stocks.len());

    for cost_stock in shop_cost_stocks {
        shop_list.push(ShopEntry {
            id: cost_stock.id as u16,
            cost: cost_stock.cost as u16,
            limit: cost_stock.vtstock.map(|v| v as u32).unwrap_or(u32::MAX),
        });
    }

    Ok(TxCommand::ShopList {
        status: 0,
        shop_list,
    })
}

pub async fn vt_potential_cost(_client: &mut Client) -> CommandResult {
    Ok(TxCommand::VtPotentialCost)
}

// Message Board
pub async fn message_count(_client: &mut Client) -> CommandResult {
    // Message board is disabled, return an error code
    Ok(TxCommand::MessageCount {
        status: 1,
        start: 0,
        count: 0,
    })
}
pub async fn message_post(_client: &mut Client) -> CommandResult {
    // Message board is disabled, return an error code
    Ok(TxCommand::MessagePost { status: 1, id: 0 })
}

// Leaderboard
pub async fn rank_values(
    _client: &mut Client,
    round: u16,
    turn: u16,
    faction: Faction,
    category: RankCategory,
    start: u32,
    count: u16,
) -> CommandResult {
    let pg = get_pool();

    let is_turn = turn > 0;

    let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT xname, pilot, (scoreNum / scoreDiv)::smallint as score FROM (SELECT xuid, ",
    );

    query_builder.push(category.query_sum_clause());

    query_builder.push(" FROM leaderboard WHERE round = ");
    query_builder.push_bind(round as i16);

    if is_turn {
        query_builder.push(" AND turn = ");
        query_builder.push_bind(turn as i16);
    }

    // Fork: one statistic per player over all sides (campaign_core::faction_swap)
    crate::campaign_core::faction_swap::push_faction_filter(&mut query_builder, faction, get_config().faction_swap.rank_per_player);

    query_builder
        .push(" GROUP BY xuid) as lb INNER JOIN accounts ON lb.xuid = accounts.xuid WHERE ");
    query_builder.push(category.query_where_clause(is_turn));

    query_builder.push(" ORDER BY score DESC LIMIT ");
    query_builder.push_bind(count as i32);

    query_builder.push(" OFFSET ");
    query_builder.push_bind(start as i32 - 1);

    #[derive(sqlx::FromRow)]
    struct RankScore {
        xname: String,
        pilot: Vec<u8>,
        score: i16,
    }

    let query = query_builder.build_query_as::<RankScore>();
    let rank_scores = query.fetch_all(pg).await?;

    let mut rank_list = Vec::new();
    for (i, rank_score) in rank_scores.iter().enumerate() {
        let rank = start + i as u32;

        let pilot_data = pilot_data_from_slice(&rank_score.pilot)?;
        let pilot_name = pilot_data_decode_name(&pilot_data)?;

        rank_list.push(RankEntry {
            rank,
            pilot_name,
            xlive_name: rank_score.xname.clone(),
            score: rank_score.score as u32,
        });
    }

    Ok(TxCommand::RankValues {
        status: 0,
        rank_list,
    })
}

async fn rank_count_internal(
    count_opt: Option<&mut u32>,
    place_opt: Option<(&mut u32, Uuid)>,
    round: u16,
    turn: u16,
    category: RankCategory,
    faction: Faction,
) -> Result<(), ClientError> {
    let pg = get_pool();
    let is_turn = turn > 0;

    if let Some(count) = count_opt {
        let mut query_builder: QueryBuilder<Postgres> =
            QueryBuilder::new("SELECT COUNT(*) FROM (SELECT ");

        query_builder.push(category.query_sum_clause());

        query_builder.push(" FROM leaderboard WHERE round = ");
        query_builder.push_bind(round as i16);

        if is_turn {
            query_builder.push(" AND turn = ");
            query_builder.push_bind(turn as i16);
        }

        crate::campaign_core::faction_swap::push_faction_filter(&mut query_builder, faction, get_config().faction_swap.rank_per_player);

        query_builder.push(" GROUP BY xuid) as lb WHERE ");
        query_builder.push(category.query_where_clause(is_turn));

        #[derive(sqlx::FromRow)]
        struct ScoreCount {
            count: i64,
        }

        let query = query_builder.build_query_as::<ScoreCount>();
        let score_count = query.fetch_one(pg).await?;

        *count = score_count.count as u32;
    }

    if let Some((place, xuid)) = place_opt {
        let mut query_builder: QueryBuilder<Postgres> = QueryBuilder::new(
            "SELECT \"rank\" FROM (SELECT xuid, ROW_NUMBER() OVER(ORDER BY (scoreNum / scoreDiv) DESC) \"rank\" FROM (SELECT xuid, ",
        );

        query_builder.push(category.query_sum_clause());

        query_builder.push(" FROM leaderboard WHERE round = ");
        query_builder.push_bind(round as i16);

        if is_turn {
            query_builder.push(" AND turn = ");
            query_builder.push_bind(turn as i16);
        }

        crate::campaign_core::faction_swap::push_faction_filter(&mut query_builder, faction, get_config().faction_swap.rank_per_player);

        query_builder.push(" GROUP BY xuid) as lb WHERE ");
        query_builder.push(category.query_where_clause(is_turn));

        query_builder.push(" ) as lb_rank WHERE xuid = ");
        query_builder.push_bind(xuid);

        #[derive(sqlx::FromRow)]
        struct ScoreRank {
            rank: i64,
        }

        let query = query_builder.build_query_as::<ScoreRank>();
        let score_rank = match query.fetch_one(pg).await {
            Ok(sc) => sc,
            Err(sqlx::Error::RowNotFound) => ScoreRank { rank: 0 },
            err => err?,
        };

        *place = score_rank.rank as u32;
    }

    Ok(())
}

pub async fn rank_count_global(
    client: &mut Client,
    round: u16,
    turn: u16,
    category: RankCategory,
) -> CommandResult {
    let mut count = 0;
    let mut place = 0;
    rank_count_internal(
        Some(&mut count),
        Some((&mut place, client.xuid)),
        round,
        turn,
        category,
        Faction::None,
    )
    .await?;

    Ok(TxCommand::RankCountGlobal {
        status: 0,
        place,
        count,
    })
}

pub async fn rank_count_faction(
    client: &mut Client,
    round: u16,
    turn: u16,
    category: RankCategory,
    faction: Faction,
) -> CommandResult {
    let mut count = 0;
    let mut place = 0;
    rank_count_internal(
        Some(&mut count),
        Some((&mut place, client.xuid)),
        round,
        turn,
        category,
        faction,
    )
    .await?;

    Ok(TxCommand::RankCountFaction {
        status: 0,
        place,
        count,
    })
}

pub async fn rank_count_categories(_client: &mut Client, round: u16, turn: u16) -> CommandResult {
    let mut count = 0;
    rank_count_internal(
        Some(&mut count),
        None,
        round,
        turn,
        RankCategory::WeaponAccuracy,
        Faction::None,
    )
    .await?;

    Ok(TxCommand::RankCountCategories {
        status: 0,
        categories: array::from_fn(|_| count),
    })
}

// Awards

/// Best (lowest) place of one award row over the four categories.
///
/// A pilot is usually placed in only some categories, the others stay NULL.
/// `Option::min` would return `None` as soon as one category is NULL (`None`
/// orders before every `Some`), which dropped every award without a place in
/// all four categories. Like the original C server (`handle_awards_available`)
/// only the set places count, and a place below 1 is not valid.
pub(crate) fn best_award_rank(ranks: [Option<i32>; 4]) -> Option<i32> {
    ranks.into_iter().flatten().filter(|&rank| rank >= 1).min()
}

/// VT id that means "no VT, supply points only".
const AWARD_NO_VT: VTID = 35;

/// VT of an award for its best place: turn awards from turn 6 on and round
/// awards (turn 0) per side from the configuration, otherwise none.
pub(crate) fn award_vt(cfg: &CampaignConfig, faction: Faction, turn: i16, rank: i32) -> VTID {
    let vt_ids: &[VTID] = if turn >= 6 {
        // End of Turn Award
        match faction {
            Faction::None => &[],
            Faction::Hsd => &cfg.hsd_turn_awards,
            Faction::Prf => &cfg.prf_turn_awards,
            Faction::Rb => &cfg.rb_turn_awards,
            Faction::Jar => &cfg.jar_turn_awards,
        }
    } else if turn == 0 {
        // End of Round Award
        match faction {
            Faction::None => &[],
            Faction::Hsd => &cfg.hsd_round_awards,
            Faction::Prf => &cfg.prf_round_awards,
            Faction::Rb => &cfg.rb_round_awards,
            Faction::Jar => &cfg.jar_round_awards,
        }
    } else {
        &[]
    };
    usize::try_from(rank - 1)
        .ok()
        .and_then(|i| vt_ids.get(i))
        .copied()
        .unwrap_or(AWARD_NO_VT)
}

pub async fn award_available(client: &mut Client) -> CommandResult {
    let pg = get_pool();
    let cfg = get_config();

    #[derive(sqlx::FromRow)]
    struct AwardRow {
        round: i16,
        turn: i16,
        rank1: Option<i32>,
        rank2: Option<i32>,
        rank3: Option<i32>,
        rank4: Option<i32>,
    }

    let award_rows: Vec<AwardRow> = sqlx::query_as("SELECT round, turn, rank1, rank2, rank3, rank4 FROM awards WHERE xuid = $1 ORDER BY round ASC, turn ASC LIMIT 128").bind(client.xuid).fetch_all(pg).await?;

    let mut award_list = Vec::new();
    for award in award_rows {
        if let Some(rank_val) = best_award_rank([award.rank1, award.rank2, award.rank3, award.rank4]) {
            award_list.push(AwardEntry {
                round: award.round as u16,
                turn: award.turn as u16,
                id: award_vt(cfg, client.faction, award.turn, rank_val),
                faction: client.faction,
            })
        }
    }

    Ok(TxCommand::AwardAvailable {
        status: 0,
        award_list,
    })
}

pub async fn award_points(_client: &mut Client, is_turn: bool) -> CommandResult {
    let cfg = get_config();

    let points = if is_turn {
        cfg.turn_points.clone()
    } else {
        cfg.round_points.clone()
    };

    Ok(TxCommand::AwardPoints { status: 0, points })
}

pub async fn award_ranks(
    client: &mut Client,
    round: u16,
    turn: u16,
    _faction: Faction,
) -> CommandResult {
    let pg = get_pool();

    #[derive(sqlx::FromRow)]
    struct AwardRow {
        rank1: Option<i32>,
        rank2: Option<i32>,
        rank3: Option<i32>,
        rank4: Option<i32>,
    }

    // No row (already claimed or never awarded): an empty list instead of a
    // database error that ends the session.
    let award_row: AwardRow = sqlx::query_as("SELECT rank1, rank2, rank3, rank4 FROM awards WHERE round = $2 AND turn = $3 AND xuid = $1").bind(client.xuid).bind(round as i16).bind(turn as i16).fetch_optional(pg).await?.unwrap_or(AwardRow { rank1: None, rank2: None, rank3: None, rank4: None });

    let mut award_list = Vec::new();

    if let Some(rank) = award_row.rank1 {
        award_list.push(AwardRankEntry {
            category: RankCategory::WeaponAccuracy,
            rank: rank as u32,
        })
    }

    // rank2 ranks the kill points (stat4, see give_turn_award), category 3 like
    // the original C server (`category_list = {1, 3, 5, 6}`), not the kill count.
    if let Some(rank) = award_row.rank2 {
        award_list.push(AwardRankEntry {
            category: RankCategory::KillPoints,
            rank: rank as u32,
        })
    }

    if let Some(rank) = award_row.rank3 {
        award_list.push(AwardRankEntry {
            category: RankCategory::MissionVictories,
            rank: rank as u32,
        })
    }

    if let Some(rank) = award_row.rank4 {
        award_list.push(AwardRankEntry {
            category: RankCategory::BaseCaptures,
            rank: rank as u32,
        })
    }

    Ok(TxCommand::AwardRanks {
        status: 0,
        award_list,
    })
}

pub async fn award_claim(
    client: &mut Client,
    round: u16,
    turn: u16,
    vt_list_in: VTIDList,
    pilot_data: PilotData,
) -> CommandResult {
    let pg = get_pool();

    let mut transaction = pg.begin().await?;
    // W935 Nachtrag 2: the pilot's lock first (W932 S2 order), it holds the
    // VT count of the slot check below.
    crate::campaign_core::hangar::lock_pilot(&mut transaction, client.xuid).await?;

    // Claim the award. Nothing is handed out (status 1, like the original C
    // server's refusal) without an open award row (claimed already, or never
    // awarded) or for VTs the award does not offer. The game claims either
    // with an empty list (supply points only) or with exactly the VT of
    // AwardAvailable (checked in game, W695).
    let ranks: Option<(Option<i32>, Option<i32>, Option<i32>, Option<i32>)> = sqlx::query_as(
        "DELETE FROM awards WHERE xuid = $1 AND round = $2 AND turn = $3 RETURNING rank1, rank2, rank3, rank4",
    )
    .bind(client.xuid)
    .bind(round as i16)
    .bind(turn as i16)
    .fetch_optional(&mut *transaction)
    .await?;
    let offered = ranks
        .and_then(|(r1, r2, r3, r4)| best_award_rank([r1, r2, r3, r4]))
        .map(|rank| award_vt(get_config(), client.faction, turn as i16, rank));
    let valid = match (offered, vt_list_in.as_slice()) {
        (None, _) => false,
        (Some(_), []) => true,
        (Some(vt), [id]) => vt != AWARD_NO_VT && *id == vt,
        (Some(_), _) => false,
    };
    if !valid {
        transaction.rollback().await?;
        return Ok(TxCommand::AwardClaim {
            status: 1,
            vt_list: Vec::new(),
        });
    }
    // W935 Nachtrag 2: the award's VT needs a free slot of the VT list
    // ([`VT_SLOTS`]); otherwise the claim is refused like an invalid one and
    // the award stays open (rollback) for a claim after a slot is free.
    if !vt_list_in.is_empty() && !vt_slots_left(&mut transaction, client.xuid, client.faction, vt_list_in.len()).await? {
        transaction.rollback().await?;
        client.log(file!(), module_path!(), line!(), 4, format_args!("AwardClaim refused (garage_full), award stays open"));
        return Ok(TxCommand::AwardClaim {
            status: 1,
            vt_list: Vec::new(),
        });
    }

    // Update pilot
    sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1")
        .bind(client.xuid)
        .bind(pilot_data)
        .execute(&mut *transaction)
        .await?;

    // Only update VTs if requested
    let mut vt_list = Vec::new();
    if !vt_list_in.is_empty() {
        let mut vt_add_counts: HashMap<VTID, u16> = HashMap::with_capacity(35);

        // Count the number of each VT type to add
        for &id in vt_list_in.iter() {
            *vt_add_counts.entry(id).or_insert(0) += 1;
        }

        #[derive(sqlx::FromRow)]
        struct ShopSerial {
            #[sqlx(rename = "type")]
            id: i16,
            serial: i64,
        }

        // Fetch all relevant VT entries from the shop and lock them to prevent duplicate VTs from being created
        let mut shop_query_builder: QueryBuilder<Postgres> =
            QueryBuilder::new("SELECT \"type\", \"serial\" FROM shop WHERE \"type\" IN (");

        let mut shop_query_separated = shop_query_builder.separated(", ");
        for &id in vt_list_in.iter() {
            shop_query_separated.push_bind(id as i16);
        }
        shop_query_separated.push_unseparated(") FOR UPDATE");

        let shop_query = shop_query_builder.build_query_as::<ShopSerial>();
        let shop_serial_stocks = shop_query.fetch_all(&mut *transaction).await?;

        for serial_stocks in shop_serial_stocks.iter() {
            let count = vt_add_counts[&(serial_stocks.id as u16)];

            // Update the serial number in the shop
            sqlx::query("UPDATE shop SET \"serial\" = \"serial\" + $2 WHERE type = $1")
                .bind(serial_stocks.id)
                .bind(count as i64)
                .execute(&mut *transaction)
                .await?;

            // Insert the new VTs into the garage
            for i in 0..count {
                let serial = serial_stocks.serial + i as i64;
                sqlx::query(
                "INSERT INTO garage (xuid, \"type\", \"serial\", faction) VALUES ($1, $2, $3, $4)",
            )
            .bind(client.xuid)
            .bind(serial_stocks.id)
            .bind(serial)
            .bind(client.faction)
            .execute(&mut *transaction)
            .await?;

                vt_list.push(VTEntry {
                    id: serial_stocks.id as u16,
                    serial: serial as u32,
                });
            }
        }
    }

    transaction.commit().await?;

    Ok(TxCommand::AwardClaim { status: 0, vt_list })
}

// Trading
//
// Fork: the game trades in a chat room of the Neutral Zone. Both players agree
// over the peer-to-peer link; then one of them asks for a token (TradeToken,
// naming the partner's pilot), hands it to the partner over the same link, and
// both send TradeUserInfo and TradeVT with that token. Upstream paired the two
// commands with a barrier only, so a client could claim any VT by type and
// serial or pair a trade with itself over two connections. Here:
//
// - a token is bound to the identity that asked for it and to the named
//   partner pilot, expires, is used once per command, and is never 0 (the game
//   treats 0 as "no token");
// - exactly the issuer and the named partner meet, as two different identities
//   with a faction, both naming each other;
// - VTs change hands only if both sides report the same swap and the giving
//   side owns every VT it gives (not sortied); both sides of a command are
//   applied in one transaction by whoever arrives second.
//
// W935: a trade refused for what it moves (items over the account or across
// the sides, VTs not owned or against the VT rules, a partner that never
// answers) is answered with status `TRADE_REFUSED` on both sides; the
// session stays. The game itself ends the campaign connection on any status
// other than 0 (and the delay status 4) of TradeUserInfo and TradeVT
// (`FUN_0011FAA0`, docs: LOC_CAMPAIGN.md "Abgelehnter Handel (W935)"); the
// Steelbound client turns this one status into "Trade failed" instead.
// Refusals an honest client cannot cause (unknown or spent token, a party
// that is not the issuer or the named partner, both sides reporting
// different swaps) still reject the command and end the session - only of
// the side that caused it (W941 S1): the other side gets `TRADE_REFUSED`.
//
// W941 (review of W935): both sides always get the same result (M1: the
// waiting side's timeout and the arriving side's booking are decided under
// the pending lock, and the booking runs in its own task, so a dropped
// connection cannot cut it in half), and a trade is booked whole or not at
// all (M2). The game books in two commands: TradeUserInfo carries both
// traded pilot records, TradeVT the VT lists. The pilot record already holds
// the VT part (its VT list `Pilot+0x3C` is changed by the trade objects of
// kind 1), so a VT part is seen at TradeUserInfo: then the VT rules are
// checked at once (a trade whose VT part would be refused is refused whole
// before anything is booked) and the pilot part is held and booked together
// with the VT part in TradeVT's transaction; if TradeVT is refused or never
// comes, nothing is booked. Docs: LOC_CAMPAIGN.md "Abgelehnter Handel".
type TradeToken = u32;

/// W935: answer status of a trade refused for its content (TradeUserInfo,
/// TradeVT). Nothing is stored; the Steelbound client shows "Trade failed".
pub const TRADE_REFUSED: u8 = 1;

/// W935: whether a refusal reason is answered in-band (`TRADE_REFUSED`, the
/// session stays) or rejects the command (protocol violation). In-band are
/// the reasons an honest pair of clients can meet: the trade's content
/// (items, VT rules, a VT gone since the offer) and a partner that left or
/// never answered.
fn trade_refusal_in_band(why: &str) -> bool {
    matches!(
        why,
        "item_other_side"
            | "item_side_change"
            | "item_not_owned"
            | "vt_not_owned"
            | "vt_for_vt_only"
            | "value_unknown"
            | "values_apart"
            | "hangar_full"
            | "garage_full"
            | "partner_gone"
            | "partner_timeout"
            | "vt_list_full"
            | "vt_part_mismatch"
            | "vt_after_pilot_part"
            | "swap_mismatch"
            | "token_expired"
    )
}

/// W941 K1: the audit outcome of a trade refused in-band, with its reason
/// (server-internal; the wire carries the status only).
pub fn trade_refused_outcome(why: Option<&str>) -> &'static str {
    match why {
        Some("item_other_side") => "refused:item_other_side",
        Some("item_side_change") => "refused:item_side_change",
        Some("item_not_owned") => "refused:item_not_owned",
        Some("vt_not_owned") => "refused:vt_not_owned",
        Some("vt_for_vt_only") => "refused:vt_for_vt_only",
        Some("value_unknown") => "refused:value_unknown",
        Some("values_apart") => "refused:values_apart",
        Some("hangar_full") => "refused:hangar_full",
        Some("garage_full") => "refused:garage_full",
        Some("partner_gone") => "refused:partner_gone",
        Some("partner_timeout") => "refused:partner_timeout",
        Some("partner_refused") => "refused:partner_refused",
        Some("vt_list_full") => "refused:vt_list_full",
        Some("vt_part_mismatch") => "refused:vt_part_mismatch",
        Some("vt_after_pilot_part") => "refused:vt_after_pilot_part",
        Some("swap_mismatch") => "refused:swap_mismatch",
        Some("token_expired") => "refused:token_expired",
        _ => "refused",
    }
}

/// Why a paired trade command was not booked. `by`: the identity that
/// broke the protocol (W941 S1: only its command is rejected, the other side
/// gets `TRADE_REFUSED`); `None`: refused for the trade's content, the same
/// answer on both sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TradeFail {
    why: &'static str,
    by: Option<Uuid>,
}

impl TradeFail {
    fn content(why: &'static str) -> Self {
        Self { why, by: None }
    }
    fn by(why: &'static str, xuid: Uuid) -> Self {
        Self { why, by: Some(xuid) }
    }
}

impl From<&'static str> for TradeFail {
    fn from(why: &'static str) -> Self {
        Self::content(why)
    }
}

/// W941 S1: the answer of one side to a failed trade command. `Ok(why)`:
/// answered in-band (`TRADE_REFUSED`); `Err`: the command is rejected.
fn trade_fail_answer(me: Uuid, fail: TradeFail) -> Result<&'static str, ClientError> {
    match fail.by {
        Some(by) if by == me => Err(ClientError::Runtime(format!("trade refused ({})", fail.why))),
        Some(_) => Ok("partner_refused"),
        None if trade_refusal_in_band(fail.why) => Ok(fail.why),
        None => Err(ClientError::Runtime(format!("trade refused ({})", fail.why))),
    }
}

/// W941 M2: the VT list of a pilot record (`Pilot+0x3C`, 60 slots of 8
/// bytes: used flag 1, type, 2 bytes, serial u32 LE). The game fills it from
/// the VT list (`FUN_000E5840`) and the trade changes it like the VTs
/// (`FUN_00109610` clears the given ones, `FUN_00109680` puts each received
/// one into the first free slot). Returns the VTs and whether no slot is free.
const PILOT_VT_OFFSET: usize = 0x3C;
const PILOT_VT_SLOTS: usize = 60;

fn pilot_vts(pilot: &[u8]) -> (Vec<(VTID, u32)>, bool) {
    let mut vts = Vec::new();
    let mut used = 0;
    for slot in 0..PILOT_VT_SLOTS {
        let Some(s) = pilot.get(PILOT_VT_OFFSET + slot * 8..PILOT_VT_OFFSET + slot * 8 + 8) else { break };
        if s[0] == 1 {
            used += 1;
            vts.push((VTID::from(s[1]), u32::from_le_bytes([s[4], s[5], s[6], s[7]])));
        }
    }
    (vts, used == PILOT_VT_SLOTS)
}

/// W941 M2 / W935 Nachtrag 3 (N1): the VTs a side received in the traded
/// pilot record: every VT that occurs there more often than in its garage
/// (duplicates included). The stored record is not consulted: a VT with the
/// serial of one there (the receiver's own offer, or one handed over by
/// market or hangar since the last save) would hide the VT part. An honest
/// receiver's game puts every received VT into the record; a VT the game
/// still lists but the garage no longer holds counts as received too, which
/// refuses the trade ("Trade failed", nothing booked: the safe side).
fn pilot_vts_received(after: &[(VTID, u32)], garage: &[(VTID, u32)]) -> Vec<(VTID, u32)> {
    let mut held: HashMap<(VTID, u32), usize> = HashMap::new();
    for v in garage {
        *held.entry(*v).or_default() += 1;
    }
    let mut out = Vec::new();
    for v in after {
        match held.get_mut(v) {
            Some(n) if *n > 0 => *n -= 1,
            _ => out.push(*v),
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// W941 M2: whether a side gives items or supply points in a TradeUserInfo
/// (some counter of the traded record below the stored one).
fn pilot_gives(before: Option<&[u8]>, after: &[u8]) -> bool {
    let Some(before) = before else { return false };
    let items = match (crate::campaign_core::items::items_of(before), crate::campaign_core::items::items_of(after)) {
        (Some(b), Some(a)) => b.iter().zip(a.iter()).any(|(b, a)| a < b),
        _ => false,
    };
    let sp = match (crate::campaign_core::checks::sp_of(before), crate::campaign_core::checks::sp_of(after)) {
        (Some(b), Some(a)) => a < b,
        _ => false,
    };
    items || sp
}

/// How long a token stays valid after TradeToken.
const TRADE_TOKEN_TTL: Duration = Duration::from_secs(180);
/// How long the first side waits for the partner's command.
const TRADE_PARTNER_WAIT: Duration = Duration::from_secs(10);
/// W935 Nachtrag 3 (N1): how long a pilot part without a VT part seen, in
/// which a side gives items or supply points, waits for a TradeVT before it
/// is booked on its own. The game sends TradeVT right after the answer to
/// TradeUserInfo (state 8 of `FUN_0005B920`), so one round trip suffices.
const TRADE_DEFER: Duration = Duration::from_secs(5);
/// Upper bound of tokens kept at once (expired ones are dropped first).
const TRADE_TOKENS_MAX: usize = 4096;
/// Upper bound of VTs one side may give in one trade (the game shows 4 slots).
const TRADE_VTS_MAX: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum TradeType {
    UserInfo = 0,
    VtList = 1,
}

#[derive(Clone, Debug)]
struct TradeTokenInfo {
    issuer: Uuid,
    issuer_name: String,
    partner_name: String,
    expires: tokio::time::Instant,
    used: [bool; 2],
    /// W941 M2: the pilot part of a TradeUserInfo with a VT part, booked
    /// with TradeVT (or never).
    held: Option<TradeHeld>,
    /// The pilot part was booked on its own (no VT part seen): a TradeVT
    /// moving VTs afterwards is refused (whole or nothing).
    pilot_booked: bool,
    /// W935 Nachtrag 3 (N1): `held` is a pilot part without a VT part seen,
    /// in which a side gives items or supply points; booked on its own when
    /// no TradeVT came within [`TRADE_DEFER`].
    deferred: bool,
    /// W935 Nachtrag 3 (N1): a TradeVT of a party arrived for this token: a
    /// deferred pilot part is only booked together with the VT part.
    vt_seen: bool,
}

/// W941 M2: a pilot part waiting for its VT part: both sides with their
/// traded records and the VTs each side was seen to give.
#[derive(Clone)]
struct TradeHeld {
    sides: [TradeSide; 2],
    gives: [Vec<(VTID, u32)>; 2],
}

impl fmt::Debug for TradeHeld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TradeHeld").field("gives", &self.gives).finish_non_exhaustive()
    }
}

/// One side of a trade command.
#[derive(Clone)]
struct TradeSide {
    xuid: Uuid,
    name: String,
    faction: Faction,
    partner_name: String,
    rx: Vec<(VTID, u32)>,
    tx: Vec<(VTID, u32)>,
    pilot: Option<PilotData>,
}

type TradeDone = tokio::sync::oneshot::Sender<Result<(), TradeFail>>;
type TradeWait = tokio::sync::oneshot::Receiver<Result<(), TradeFail>>;

struct TradePending {
    side: TradeSide,
    done: TradeDone,
}

static TRADE_TOKENS: LazyLock<Mutex<HashMap<TradeToken, TradeTokenInfo>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static TRADE_PENDING: LazyLock<Mutex<HashMap<(TradeToken, TradeType), TradePending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static TRADE_TOKEN_NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Pilot names as the game sends them: up to 16 bytes, padded with spaces.
fn trade_name(name: &str) -> String {
    name.trim_end_matches([' ', '\0']).to_ascii_lowercase()
}

/// Next token: never 0, not predictable from the previous trade alone.
fn trade_token_next() -> TradeToken {
    use std::sync::atomic::Ordering;
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() ^ (d.as_secs() as u32).rotate_left(13))
        .unwrap_or(1)
        | 1;
    let _ = TRADE_TOKEN_NEXT.compare_exchange(0, seed, Ordering::Relaxed, Ordering::Relaxed);
    loop {
        // Weyl sequence plus a bijective finalizer: distinct for 2^32 calls.
        let n = TRADE_TOKEN_NEXT.fetch_add(0x9E37_79B9, Ordering::Relaxed);
        let mut x = n ^ (n >> 16);
        x = x.wrapping_mul(0x7FEB_352D);
        x ^= x >> 15;
        x = x.wrapping_mul(0x846C_A68B);
        x ^= x >> 16;
        if x != 0 {
            return x;
        }
    }
}

/// Whether `side` may use the token: the issuer naming the partner, or the
/// partner (another identity, the named pilot) naming the issuer.
fn trade_token_admits(info: &TradeTokenInfo, side: &TradeSide) -> bool {
    if side.xuid == info.issuer {
        trade_name(&side.partner_name) == info.partner_name
    } else {
        trade_name(&side.name) == info.partner_name && trade_name(&side.partner_name) == info.issuer_name
    }
}

/// Whether two sides form one trade: two different identities with a faction
/// that name each other.
fn trade_pair_ok(a: &TradeSide, b: &TradeSide) -> Result<(), &'static str> {
    if a.xuid == b.xuid {
        return Err("same_identity");
    }
    if matches!(a.faction, Faction::None) || matches!(b.faction, Faction::None) {
        return Err("no_faction");
    }
    if trade_name(&a.partner_name) != trade_name(&b.name) || trade_name(&b.partner_name) != trade_name(&a.name) {
        return Err("partner_mismatch");
    }
    Ok(())
}

/// Both sides must report the same swap; nobody gives a VT twice.
fn trade_vt_swap_ok(a: &TradeSide, b: &TradeSide) -> Result<(), &'static str> {
    if a.tx.len() > TRADE_VTS_MAX || b.tx.len() > TRADE_VTS_MAX {
        return Err("too_many_vts");
    }
    let sorted = |v: &Vec<(VTID, u32)>| {
        let mut v = v.clone();
        v.sort_unstable();
        v
    };
    let (a_tx, b_tx) = (sorted(&a.tx), sorted(&b.tx));
    if a_tx.windows(2).any(|w| w[0] == w[1]) || b_tx.windows(2).any(|w| w[0] == w[1]) {
        return Err("duplicate_vt");
    }
    if a_tx != sorted(&b.rx) || b_tx != sorted(&a.rx) {
        return Err("swap_mismatch");
    }
    // W935 Nachtrag 3: a VT id is unique (garage primary key), so no honest
    // swap moves one both ways. Moved one after the other, it would come
    // back to its owner while the pilot part is booked.
    if a_tx.iter().any(|v| b_tx.binary_search(v).is_ok()) {
        return Err("swap_mismatch");
    }
    Ok(())
}

/// TradeToken: remember who asked for it and for which partner.
async fn trade_token_issue(issuer: Uuid, issuer_name: &str, partner_name: &str) -> Option<TradeToken> {
    let partner = trade_name(partner_name);
    if partner.is_empty() || partner == trade_name(issuer_name) {
        return None;
    }
    let now = tokio::time::Instant::now();
    let mut tokens = TRADE_TOKENS.lock().await;
    tokens.retain(|_, t| t.expires > now && t.issuer != issuer); // one open token per identity
    if tokens.len() >= TRADE_TOKENS_MAX {
        return None;
    }
    let token = loop {
        let t = trade_token_next();
        if !tokens.contains_key(&t) {
            break t;
        }
    };
    tokens.insert(
        token,
        TradeTokenInfo {
            issuer,
            issuer_name: trade_name(issuer_name),
            partner_name: partner,
            expires: now + TRADE_TOKEN_TTL,
            used: [false; 2],
            held: None,
            pilot_booked: false,
            deferred: false,
            vt_seen: false,
        },
    );
    Some(token)
}

enum TradeMeet {
    /// Arrived second: the first side and its channel to report the result to.
    Second(TradeSide, TradeDone),
    /// Arrived first: wait for the result.
    First(TradeWait),
}

/// Bring the two sides of one command together (no database access).
async fn trade_meet(trade_type: TradeType, token: TradeToken, side: TradeSide) -> Result<TradeMeet, TradeFail> {
    let me = side.xuid;
    {
        let now = tokio::time::Instant::now();
        let tokens = TRADE_TOKENS.lock().await;
        let info = match tokens.get(&token) {
            Some(info) if info.expires > now => info,
            // W935 Nachtrag 3 (K2): a party's command after the token's TTL
            // while nothing was booked with it: refused in-band (both sides
            // arrive here on their own). A token dropped already cannot be
            // told from a forged one.
            Some(info) if trade_token_admits(info, &side) && !info.pilot_booked => {
                return Err(TradeFail::content("token_expired"));
            }
            _ => return Err(TradeFail::by("unknown_token", me)),
        };
        if info.used[trade_type as usize] {
            return Err(TradeFail::by("token_used", me));
        }
        if !trade_token_admits(info, &side) {
            return Err(TradeFail::by("not_a_party", me));
        }
    }
    let mut pending = TRADE_PENDING.lock().await;
    match pending.remove(&(token, trade_type)) {
        Some(first) if !first.done.is_closed() => {
            if let Err(why) = trade_pair_ok(&first.side, &side) {
                // W941 S1: the side that arrives with data contradicting the
                // waiting side's is the one that broke the protocol (both
                // were admitted by the token on their own); a side without a
                // faction is to blame for itself.
                let by = if matches!(first.side.faction, Faction::None) { first.side.xuid } else { me };
                let fail = TradeFail::by(why, by);
                let _ = first.done.send(Err(fail));
                return Err(fail);
            }
            if let Some(info) = TRADE_TOKENS.lock().await.get_mut(&token) {
                info.used[trade_type as usize] = true;
            }
            Ok(TradeMeet::Second(first.side, first.done))
        }
        _ => {
            // Nobody waiting (or the first side gave up already): wait here.
            let (done, wait) = tokio::sync::oneshot::channel();
            pending.insert((token, trade_type), TradePending { side, done });
            Ok(TradeMeet::First(wait))
        }
    }
}

/// Test hook: rendezvous timing per token (see [`trade_timing`]).
#[cfg(test)]
pub(crate) static TRADE_TEST_TIMING: LazyLock<std::sync::Mutex<HashMap<TradeToken, (Duration, Duration)>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Timing of the rendezvous: how long the first side waits for the partner,
/// and a delay before the booking (0). Both can be set for tests of the
/// race at the end of the wait: unit tests per token
/// ([`TRADE_TEST_TIMING`]), end-to-end tests by `SBCAMPAIGN_TEST_TRADE_WAIT_MS`
/// and `SBCAMPAIGN_TEST_TRADE_APPLY_DELAY_MS`, read only by a test build
/// (Cargo feature `test-hooks`; W935 Nachtrag 2: the release build has
/// neither the switches nor their names).
fn trade_timing(token: TradeToken) -> (Duration, Duration) {
    #[cfg(test)]
    if let Some(t) = TRADE_TEST_TIMING.lock().unwrap().get(&token) {
        return *t;
    }
    let _ = token;
    #[cfg(feature = "test-hooks")]
    {
        static ENV: LazyLock<(Duration, Duration)> = LazyLock::new(|| {
            let ms = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok()).map(Duration::from_millis);
            let (wait, delay) = (ms("SBCAMPAIGN_TEST_TRADE_WAIT_MS"), ms("SBCAMPAIGN_TEST_TRADE_APPLY_DELAY_MS"));
            if wait.is_some() || delay.is_some() {
                let _ = systemd_log!(4, "trade test timing set (wait {:?}, booking delay {:?}) - test build only", wait, delay);
            }
            (wait.unwrap_or(TRADE_PARTNER_WAIT), delay.unwrap_or(Duration::ZERO))
        });
        *ENV
    }
    #[cfg(not(feature = "test-hooks"))]
    (TRADE_PARTNER_WAIT, Duration::ZERO)
}

/// Test hook: how long a deferred pilot part waits for a TradeVT, per token.
#[cfg(test)]
pub(crate) static TRADE_TEST_DEFER: LazyLock<std::sync::Mutex<HashMap<TradeToken, Duration>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// W935 Nachtrag 3 (N1): how long a deferred pilot part waits for a TradeVT
/// ([`TRADE_DEFER`]); unit tests per token ([`TRADE_TEST_DEFER`]), end-to-end
/// tests by `SBCAMPAIGN_TEST_TRADE_DEFER_MS` in a test build only (Cargo
/// feature `test-hooks`).
fn trade_defer(token: TradeToken) -> Duration {
    #[cfg(test)]
    if let Some(t) = TRADE_TEST_DEFER.lock().unwrap().get(&token) {
        return *t;
    }
    let _ = token;
    #[cfg(feature = "test-hooks")]
    {
        static ENV: LazyLock<Duration> = LazyLock::new(|| {
            match std::env::var("SBCAMPAIGN_TEST_TRADE_DEFER_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
                Some(ms) => {
                    let _ = systemd_log!(4, "trade test defer set ({} ms) - test build only", ms);
                    Duration::from_millis(ms)
                }
                None => TRADE_DEFER,
            }
        });
        *ENV
    }
    #[cfg(not(feature = "test-hooks"))]
    TRADE_DEFER
}

/// Run one trade command: meet the partner, then `apply` both sides once.
/// `Ok(Err(why))`: not booked, answered with `TRADE_REFUSED` (W935); `Err`:
/// this side broke the protocol, the command is rejected.
///
/// W941 M1/S2: both sides always learn the same result. The side arriving
/// second books in a task of its own (a connection dropped meanwhile cannot
/// stop it between the commit and the report); the waiting side gives up at
/// the end of its wait only while its entry is still pending (under the
/// pending lock, where the second side takes it), otherwise it waits for
/// the booking's result.
async fn trade_run<F, Fut>(
    trade_type: TradeType,
    token: TradeToken,
    side: TradeSide,
    apply: F,
) -> Result<Result<(), &'static str>, ClientError>
where
    F: FnOnce(TradeSide, TradeSide) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), TradeFail>> + Send + 'static,
{
    let me = side.xuid;
    let (wait_for, delay) = trade_timing(token);
    let outcome = match trade_meet(trade_type, token, side.clone()).await {
        Err(fail) => Err(fail),
        Ok(TradeMeet::First(mut wait)) => match timeout(wait_for, &mut wait).await {
            Ok(Ok(result)) => result,
            // The booking task ended without a result (it panicked): its
            // transaction was dropped, nothing is stored.
            Ok(Err(_)) => Err(TradeFail::content("partner_gone")),
            Err(_) => {
                let still_mine = {
                    let mut pending = TRADE_PENDING.lock().await;
                    let mine = pending.get(&(token, trade_type)).is_some_and(|p| p.side.xuid == me);
                    if mine {
                        pending.remove(&(token, trade_type));
                    }
                    mine
                };
                if still_mine {
                    Err(TradeFail::content("partner_timeout"))
                } else {
                    // The partner took the entry just before: its booking
                    // decides, for both sides.
                    let _ = systemd_log!(6, "trade: wait over while the partner books, waiting for its result");
                    match wait.await {
                        Ok(result) => result,
                        Err(_) => Err(TradeFail::content("partner_gone")),
                    }
                }
            }
        },
        Ok(TradeMeet::Second(first, done)) => {
            let booking = tokio::spawn(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let result = apply(first, side).await;
                let _ = done.send(result);
                result
            });
            booking.await.unwrap_or(Err(TradeFail::content("database")))
        }
    };
    match outcome {
        Ok(()) => Ok(Ok(())),
        Err(fail) => trade_fail_answer(me, fail).map(Err),
    }
}

/// Pilot name of an account as the game knows it (pilot data +0x28), not the gamertag (`xname`).
async fn trade_pilot_name(xuid: Uuid) -> Option<String> {
    let pilot: Option<Vec<u8>> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1")
        .bind(xuid)
        .fetch_optional(get_pool())
        .await
        .ok()??;
    let name = pilot_data_decode_name(&pilot_data_from_slice(&pilot?).ok()?).ok()?;
    (!trade_name(&name).is_empty()).then_some(name)
}

async fn trade_side(xuid: Uuid, faction: Faction, partner_name: String) -> Result<TradeSide, ClientError> {
    let name = trade_pilot_name(xuid)
        .await
        .ok_or_else(|| ClientError::Runtime("trade refused (no_pilot)".to_owned()))?;
    Ok(TradeSide {
        xuid,
        name,
        faction,
        partner_name,
        rx: Vec::new(),
        tx: Vec::new(),
        pilot: None,
    })
}

pub async fn trade_token(client: &mut Client, pilot_name: String) -> CommandResult {
    let own = match trade_pilot_name(client.xuid).await {
        Some(name) if !matches!(client.faction, Faction::None) => name,
        _ => return Ok(TxCommand::TradeToken { status: 1, token: 0 }),
    };
    match trade_token_issue(client.xuid, &own, &pilot_name).await {
        Some(token) => Ok(TxCommand::TradeToken { status: 0, token }),
        None => Ok(TxCommand::TradeToken { status: 1, token: 0 }),
    }
}

/// The pilot part of a trade in the caller's transaction: both pilots'
/// locks (sorted), both traded records stored, supply points and items
/// moved on their accounts. Returns the stored records from before, or the
/// item refusal (the caller drops the transaction, then audits it).
async fn trade_pilot_part(
    transaction: &mut sqlx::PgConnection,
    a: &TradeSide,
    b: &TradeSide,
) -> Result<Result<[Option<Vec<u8>>; 2], crate::campaign_core::items::TradeRefused>, sqlx::Error> {
    // Fork (W919 Nachtrag 4): both pilots' locks first (sorted), then
    // their records, the order of every account change (checks::lock).
    let mut both = [a.xuid, b.xuid];
    both.sort();
    crate::campaign_core::hangar::lock_pilot(&mut *transaction, both[0]).await?;
    crate::campaign_core::hangar::lock_pilot(&mut *transaction, both[1]).await?;
    // Fork (W849): supply points handed over in the trade move on the
    // supply point accounts (campaign_core::checks::credit_trade).
    let mut sp = [(a.xuid, None, None), (b.xuid, None, None)];
    let mut befores: [Option<Vec<u8>>; 2] = [None, None];
    for (i, s) in [a, b].into_iter().enumerate() {
        let before: Option<Option<Vec<u8>>> = sqlx::query_scalar("SELECT pilot FROM accounts WHERE xuid = $1 FOR UPDATE")
            .bind(s.xuid)
            .fetch_optional(&mut *transaction)
            .await?;
        let pilot = s.pilot.expect("pilot data of a TradeUserInfo side");
        befores[i] = before.flatten();
        sp[i] = (s.xuid, befores[i].as_deref().and_then(crate::campaign_core::checks::sp_of), crate::campaign_core::checks::sp_of(&pilot));
        sqlx::query("UPDATE accounts SET pilot = $2 WHERE xuid = $1")
            .bind(s.xuid)
            .bind(pilot)
            .execute(&mut *transaction)
            .await?;
    }
    crate::campaign_core::checks::credit_trade(&mut *transaction, crate::campaign_core::checks::config(), sp).await?;
    // Fork (W924 I6): items handed over move on the item accounts,
    // only on the same side and as far as the giver holds them;
    // refused in `enforce` otherwise (nothing is stored).
    let (pa, pb) = (a.pilot.expect("pilot data"), b.pilot.expect("pilot data"));
    let items = crate::campaign_core::items::credit_trade(
        &mut *transaction,
        &crate::campaign_core::checks::config().items,
        a.faction as u8 == b.faction as u8,
        [
            crate::campaign_core::items::TradeParty { player: a.xuid, before: befores[0].as_deref(), after: &pa },
            crate::campaign_core::items::TradeParty { player: b.xuid, before: befores[1].as_deref(), after: &pb },
        ],
        chrono::Utc::now(),
    )
    .await?;
    Ok(items.map(|()| befores))
}

/// An item refusal of the pilot part: audited (own transaction) after the
/// caller dropped its transaction.
async fn trade_pilot_refused(refused: crate::campaign_core::items::TradeRefused) -> TradeFail {
    match refused.audit(get_pool(), &crate::campaign_core::checks::config().items).await {
        Ok(()) => TradeFail::content(refused.wire()),
        Err(_) => TradeFail::content("database"),
    }
}

/// W941 M2: the VT part seen in a TradeUserInfo: what each side gives (what
/// the other side's traded record received), and whether a side's VT list
/// is full while it gives items or supply points (a received VT would have
/// found no slot, so its VT part cannot be seen).
async fn trade_vt_part_seen(
    transaction: &mut sqlx::PgConnection,
    sides: [&TradeSide; 2],
    befores: &[Option<Vec<u8>>; 2],
) -> Result<([Vec<(VTID, u32)>; 2], bool), sqlx::Error> {
    let mut received: [Vec<(VTID, u32)>; 2] = [Vec::new(), Vec::new()];
    let mut unclear = false;
    for (i, s) in sides.into_iter().enumerate() {
        let after = s.pilot.expect("pilot data of a TradeUserInfo side");
        let (after_vts, full) = pilot_vts(&after);
        let garage: Vec<(i16, i64)> = sqlx::query_as("SELECT \"type\", \"serial\" FROM garage WHERE xuid = $1")
            .bind(s.xuid)
            .fetch_all(&mut *transaction)
            .await?;
        let garage: Vec<(VTID, u32)> = garage.into_iter().map(|(t, n)| (t as VTID, n as u32)).collect();
        received[i] = pilot_vts_received(&after_vts, &garage);
        unclear |= full && pilot_gives(befores[i].as_deref(), &after);
    }
    // Side 0 gives what side 1 received and the other way round.
    let [r0, r1] = received;
    Ok(([r1, r0], unclear))
}

/// What happened to the pilot part of a TradeUserInfo.
enum PilotPart {
    Booked,
    Held(TradeHeld),
    /// W935 Nachtrag 3 (N1): no VT part seen, but a side gives items or
    /// supply points: booked after [`TRADE_DEFER`] unless a TradeVT came.
    Deferred(TradeHeld),
}

pub async fn trade_user_info(
    client: &mut Client,
    pilot_name: String,
    token: u32,
    pilot_data: PilotData,
) -> CommandResult {
    let mut side = trade_side(client.xuid, client.faction, pilot_name).await?;
    side.pilot = Some(pilot_data);
    let outcome = trade_run(TradeType::UserInfo, token, side, move |a, b| async move {
        let pg = get_pool();
        let part = async {
            let mut transaction = pg.begin().await?;
            let befores = match trade_pilot_part(&mut transaction, &a, &b).await? {
                Ok(befores) => befores,
                Err(refused) => {
                    drop(transaction);
                    return Ok(Err(trade_pilot_refused(refused).await));
                }
            };
            let (gives, unclear) = trade_vt_part_seen(&mut transaction, [&a, &b], &befores).await?;
            if gives[0].is_empty() && gives[1].is_empty() {
                if unclear {
                    // W941 M2: items or supply points given by a side whose VT
                    // list has no free slot: a VT promised in return could
                    // not be seen. Refused whole (nothing is stored).
                    return Ok(Err(TradeFail::content("vt_list_full")));
                }
                let gives_items = pilot_gives(befores[0].as_deref(), &a.pilot.expect("pilot data"))
                    || pilot_gives(befores[1].as_deref(), &b.pilot.expect("pilot data"));
                if !gives_items {
                    transaction.commit().await?;
                    return Ok(Ok(PilotPart::Booked));
                }
                // W935 Nachtrag 3 (N1): a VT part can stay unseen (the side
                // giving items also gives a VT and "receives" one with the
                // same id, the other side hides the VT it receives). Keep
                // the pilot part until it is clear no TradeVT follows.
                drop(transaction); // nothing stored yet
                return Ok(Ok(PilotPart::Deferred(TradeHeld { sides: [a.clone(), b.clone()], gives: [Vec::new(), Vec::new()] })));
            }
            // W941 M2: a VT part follows. Refuse the whole trade now if the VT
            // part would be refused, and keep the pilot part for TradeVT.
            let check = if get_config().steelbound_rules.enabled {
                crate::campaign_core::hangar::trade_allowed(&mut transaction, (a.xuid, a.faction, &gives[0]), (b.xuid, b.faction, &gives[1])).await
            } else {
                match trade_vts_owned(&mut transaction, [(a.xuid, &gives[0]), (b.xuid, &gives[1])]).await {
                    Ok(()) => trade_slots(&mut transaction, (a.xuid, a.faction, &gives[0]), (b.xuid, b.faction, &gives[1])).await,
                    Err(why) => Err(why),
                }
            };
            drop(transaction); // nothing stored yet
            if let Err(why) = check {
                return Ok(Err(TradeFail::content(why)));
            }
            Ok(Ok(PilotPart::Held(TradeHeld { sides: [a.clone(), b.clone()], gives })))
        };
        let part: Result<Result<PilotPart, TradeFail>, sqlx::Error> = part.await;
        let part = match part {
            Ok(r) => r?,
            Err(_) => return Err(TradeFail::content("database")),
        };
        // Mark the token (it lives until its TTL; a new token of the issuer
        // drops it together with a held part).
        let mut tokens = TRADE_TOKENS.lock().await;
        let Some(info) = tokens.get_mut(&token) else {
            // Gone meanwhile (the issuer asked for a new token): a held part
            // is dropped with it; a booked part stays booked.
            return match part {
                PilotPart::Booked => Ok(()),
                PilotPart::Held(_) | PilotPart::Deferred(_) => Err(TradeFail::content("partner_gone")),
            };
        };
        match part {
            PilotPart::Booked => info.pilot_booked = true,
            PilotPart::Held(held) => info.held = Some(held),
            PilotPart::Deferred(held) => {
                let parties = [held.sides[0].xuid, held.sides[1].xuid];
                info.held = Some(held);
                info.deferred = true;
                drop(tokens);
                // Before the answers go out: the parties' next commands wait
                // for the decision ([`trade_deferred_wait`]).
                let defer = trade_defer(token);
                let until = tokio::time::Instant::now() + defer + TRADE_PARTNER_WAIT;
                let mut deferred = TRADE_DEFERRED.lock().await;
                for x in parties {
                    deferred.insert(x, (token, until));
                }
                drop(deferred);
                tokio::spawn(trade_deferred_settle(token, parties, defer));
            }
        }
        Ok(())
    })
    .await?;

    let status = trade_status(client, "TradeUserInfo", outcome);
    Ok(TxCommand::TradeUserInfo { status, delay: 0, refused: outcome.err() })
}

/// Without the Steelbound rules a VT part is checked at TradeUserInfo for
/// ownership only (in the giver's garage, not sortied).
async fn trade_vts_owned(transaction: &mut sqlx::PgConnection, gives: [(Uuid, &Vec<(VTID, u32)>); 2]) -> Result<(), &'static str> {
    for (giver, list) in gives {
        for &(id, serial) in list {
            let owned: Option<bool> = sqlx::query_scalar(
                "SELECT true FROM garage WHERE xuid = $1 AND \"type\" = $2 AND \"serial\" = $3 AND NOT sortied",
            )
            .bind(giver)
            .bind(id as i16)
            .bind(serial as i64)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(|_| "database")?;
            if owned.is_none() {
                return Err("vt_not_owned");
            }
        }
    }
    Ok(())
}

/// W935 Nachtrag 2: without the campaign rules a VT swap is checked for the
/// VT list bound only ([`VT_SLOTS`], `garage_full`); with them
/// [`crate::campaign_core::hangar::trade_allowed`] checks it.
async fn trade_slots(
    transaction: &mut sqlx::PgConnection,
    a: (Uuid, Faction, &[(VTID, u32)]),
    b: (Uuid, Faction, &[(VTID, u32)]),
) -> Result<(), &'static str> {
    let conv = |l: &[(VTID, u32)]| l.iter().map(|&(t, s)| (t as i16, i64::from(s))).collect::<Vec<_>>();
    let (la, lb) = (conv(a.2), conv(b.2));
    match crate::campaign_core::hangar::swap_slots(transaction, (a.0, a.1, &la), (b.0, b.1, &lb)).await {
        Ok(true) => Ok(()),
        Ok(false) => Err("garage_full"),
        Err(_) => Err("database"),
    }
}

/// W935: answer status of a trade command; logs an in-band refusal.
fn trade_status(client: &Client, command: &str, outcome: Result<(), &'static str>) -> u8 {
    match outcome {
        Ok(()) => 0,
        Err(why) => {
            client.log(file!(), module_path!(), line!(), 5, format_args!("{command} refused ({why}), answered with status {TRADE_REFUSED}"));
            TRADE_REFUSED
        }
    }
}

/// W941 S1: both sides must report the same swap; a list that is broken on
/// its own (too long, a VT twice) is its sender's fault. W935 Nachtrag 3
/// (N3): a swap the two lists disagree on cannot be blamed on either side
/// (the side sending first can lie as well as the second), so it is refused
/// in-band on both sides (`swap_mismatch`, nothing moved).
fn trade_vt_swap_check(a: &TradeSide, b: &TradeSide) -> Result<(), TradeFail> {
    for s in [a, b] {
        if s.tx.len() > TRADE_VTS_MAX {
            return Err(TradeFail::by("too_many_vts", s.xuid));
        }
        let mut tx = s.tx.clone();
        tx.sort_unstable();
        if tx.windows(2).any(|w| w[0] == w[1]) {
            return Err(TradeFail::by("duplicate_vt", s.xuid));
        }
    }
    trade_vt_swap_ok(a, b).map_err(|why| match why {
        "swap_mismatch" => TradeFail::content(why),
        _ => TradeFail::by(why, b.xuid),
    })
}

/// W935 Nachtrag 3 (N1): parties of a deferred pilot part and its token.
/// The deadline bounds a party's wait should the settling task fail.
static TRADE_DEFERRED: LazyLock<Mutex<HashMap<Uuid, (TradeToken, tokio::time::Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// W935 Nachtrag 3 (N1): a party's TradeVT arrived: a deferred pilot part of
/// the token is only booked together with the VT part from now on.
async fn trade_vt_arrived(token: TradeToken, side: &TradeSide) {
    let mut tokens = TRADE_TOKENS.lock().await;
    if let Some(info) = tokens.get_mut(&token) {
        if trade_token_admits(info, side) {
            info.vt_seen = true;
        }
    }
}

/// W935 Nachtrag 3 (N1): book a deferred pilot part on its own after
/// `defer`, unless a TradeVT arrived (then TradeVT books it with the VT part,
/// or nothing is booked). Releases the parties' waiting commands.
async fn trade_deferred_settle(token: TradeToken, parties: [Uuid; 2], defer: Duration) {
    tokio::time::sleep(defer).await;
    let held = {
        let mut tokens = TRADE_TOKENS.lock().await;
        match tokens.get_mut(&token) {
            Some(info) if info.deferred => {
                info.deferred = false;
                if info.vt_seen {
                    None
                } else {
                    // Decided now: a TradeVT moving VTs later is refused.
                    info.pilot_booked = true;
                    info.held.take()
                }
            }
            _ => None,
        }
    };
    if let Some(h) = held {
        let booked = async {
            let mut transaction = get_pool().begin().await?;
            match trade_pilot_part(&mut transaction, &h.sides[0], &h.sides[1]).await? {
                Ok(_) => transaction.commit().await.map(|()| None),
                Err(refused) => {
                    drop(transaction);
                    Ok(Some(refused))
                }
            }
        };
        match booked.await {
            Ok(None) => {
                let _ = systemd_log!(6, "trade: pilot part booked after {:?} without TradeVT", defer);
            }
            Ok(Some(refused)) => {
                // Changed meanwhile (the item check ran at TradeUserInfo):
                // nothing booked, audited.
                let _ = trade_pilot_refused(refused).await;
                let _ = systemd_log!(4, "trade: deferred pilot part refused at booking, nothing booked");
            }
            Err(err) => {
                let _ = systemd_log!(3, "trade: deferred pilot part not booked ({})", err);
            }
        }
    }
    let mut deferred = TRADE_DEFERRED.lock().await;
    for x in parties {
        if deferred.get(&x).is_some_and(|(t, _)| *t == token) {
            deferred.remove(&x);
        }
    }
}

/// W935 Nachtrag 3 (N1): every command of a party of a deferred pilot part
/// except TradeVT waits until it is decided (at most [`TRADE_DEFER`] and
/// the booking), so no command sees the trade half done.
pub async fn trade_deferred_wait(xuid: Uuid) {
    loop {
        let until = match TRADE_DEFERRED.lock().await.get(&xuid) {
            Some(&(_, until)) => until,
            None => return,
        };
        if tokio::time::Instant::now() >= until {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// W941 M2: the held pilot part of a token (taken), and whether a pilot
/// part was booked on its own.
async fn trade_take_held(token: TradeToken) -> (Option<TradeHeld>, bool) {
    let mut tokens = TRADE_TOKENS.lock().await;
    match tokens.get_mut(&token) {
        Some(info) => (info.held.take(), info.pilot_booked),
        None => (None, false),
    }
}

pub async fn trade_vt(
    client: &mut Client,
    token: u32,
    pilot_name: String,
    rx_vt_list: VTEntryList,
    tx_vt_list: VTEntryList,
) -> CommandResult {
    let mut side = trade_side(client.xuid, client.faction, pilot_name).await?;
    side.rx = rx_vt_list.iter().map(|vt| (vt.id, vt.serial)).collect();
    side.tx = tx_vt_list.iter().map(|vt| (vt.id, vt.serial)).collect();
    trade_vt_arrived(token, &side).await;
    let outcome = trade_run(TradeType::VtList, token, side, move |a, b| async move {
        trade_vt_swap_check(&a, &b)?;
        let (held, pilot_booked) = trade_take_held(token).await;
        if pilot_booked && (!a.tx.is_empty() || !b.tx.is_empty()) {
            // W941 M2: the pilot part was booked without a VT part in sight.
            return Err(TradeFail::content("vt_after_pilot_part"));
        }
        if let Some(h) = &held {
            // Every VT seen in the traded records must be in the swap.
            for (s, gives) in h.sides.iter().zip(h.gives.iter()) {
                let tx = if s.xuid == a.xuid { &a.tx } else { &b.tx };
                if gives.iter().any(|v| !tx.contains(v)) {
                    return Err(TradeFail::content("vt_part_mismatch"));
                }
            }
        }
        let pg = get_pool();
        let mut transaction = pg.begin().await.map_err(|_| "database")?;
        if let Some(h) = held {
            // W941 M2: the held pilot part, in the same transaction.
            match trade_pilot_part(&mut transaction, &h.sides[0], &h.sides[1]).await {
                Ok(Ok(_)) => {}
                Ok(Err(refused)) => {
                    drop(transaction);
                    return Err(trade_pilot_refused(refused).await);
                }
                Err(_) => return Err(TradeFail::content("database")),
            }
        }
        if get_config().steelbound_rules.enabled {
            // Fork (W830, K10): VT for VT, values at most 30 % apart, hangars
            // within 600, VT lists within 60 (W935 Nachtrag 2).
            crate::campaign_core::hangar::trade_allowed(&mut transaction, (a.xuid, a.faction, &a.tx), (b.xuid, b.faction, &b.tx)).await?;
        } else {
            // W935 Nachtrag 2: VT lists within 60 without the rules too.
            trade_slots(&mut transaction, (a.xuid, a.faction, &a.tx), (b.xuid, b.faction, &b.tx)).await?;
        }
        for (giver, receiver) in [(&a, &b), (&b, &a)] {
            for &(id, serial) in giver.tx.iter() {
                let moved = sqlx::query(
                    "UPDATE garage SET xuid = $3, faction = $4, sortied = false \
                     WHERE xuid = $1 AND \"type\" = $2 AND \"serial\" = $5 AND NOT sortied",
                )
                .bind(giver.xuid)
                .bind(id as i16)
                .bind(receiver.xuid)
                .bind(receiver.faction)
                .bind(serial as i64)
                .execute(&mut *transaction)
                .await
                .map_err(|_| "database")?;
                if moved.rows_affected() != 1 {
                    return Err(TradeFail::content("vt_not_owned")); // dropping the transaction rolls back
                }
            }
        }
        transaction.commit().await.map_err(|_| TradeFail::content("database"))
    })
    .await?;

    match trade_status(client, "TradeVT", outcome) {
        0 => Ok(TxCommand::TradeVT { status: 0, vt_list: rx_vt_list, refused: None }),
        // Nothing moved: no VT list to take over.
        status => Ok(TxCommand::TradeVT { status, vt_list: VTEntryList::default(), refused: outcome.err() }),
    }
}

#[cfg(test)]
mod trade_tests {
    use super::*;

    fn side(n: u128, name: &str, partner: &str) -> TradeSide {
        TradeSide {
            xuid: Uuid::from_u128(n),
            name: name.to_owned(),
            faction: Faction::Hsd,
            partner_name: partner.to_owned(),
            rx: Vec::new(),
            tx: Vec::new(),
            pilot: None,
        }
    }

    fn info(issuer: u128, issuer_name: &str, partner: &str) -> TradeTokenInfo {
        TradeTokenInfo {
            issuer: Uuid::from_u128(issuer),
            issuer_name: trade_name(issuer_name),
            partner_name: trade_name(partner),
            expires: tokio::time::Instant::now() + TRADE_TOKEN_TTL,
            used: [false; 2],
            held: None,
            pilot_booked: false,
            deferred: false,
            vt_seen: false,
        }
    }

    /// W935 Nachtrag 3 (K2): a party's command after the token's TTL is
    /// refused in-band while nothing was booked with the token; otherwise,
    /// and for strangers, it stays a rejected command.
    #[test]
    fn w935_k2_expired_token_in_band_when_nothing_booked() {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let token = trade_token_issue(Uuid::from_u128(71), "KKA", "KKB").await.unwrap();
            let expire = |booked: bool| async move {
                let mut tokens = TRADE_TOKENS.lock().await;
                let info = tokens.get_mut(&token).unwrap();
                info.expires = tokio::time::Instant::now() - Duration::from_secs(1);
                info.pilot_booked = booked;
            };
            expire(false).await;
            for (n, me, partner) in [(71, "KKA", "KKB"), (72, "KKB", "KKA")] {
                let r = trade_meet(TradeType::VtList, token, side(n, me, partner)).await;
                assert!(matches!(r, Err(TradeFail { why: "token_expired", by: None })), "{me}");
                assert_eq!(trade_fail_answer(Uuid::from_u128(n), TradeFail::content("token_expired")).unwrap(), "token_expired");
            }
            assert!(matches!(trade_meet(TradeType::VtList, token, side(73, "KKC", "KKA")).await, Err(TradeFail { why: "unknown_token", .. })));
            expire(true).await;
            assert!(matches!(trade_meet(TradeType::VtList, token, side(71, "KKA", "KKB")).await, Err(TradeFail { why: "unknown_token", .. })));
        });
    }

    /// W935 Nachtrag 3: a VT id is unique, so a swap moving one both ways is
    /// refused (in-band, nobody to blame).
    #[test]
    fn w935_swap_same_vt_both_ways_refused() {
        let mut a = side(1, "AAA", "BBB");
        let mut b = side(2, "BBB", "AAA");
        a.tx = vec![(4, 2)];
        a.rx = vec![(4, 2)];
        b.tx = vec![(4, 2)];
        b.rx = vec![(4, 2)];
        assert_eq!(trade_vt_swap_ok(&a, &b), Err("swap_mismatch"));
        assert_eq!(trade_vt_swap_check(&a, &b), Err(TradeFail::content("swap_mismatch")));
        a.tx = vec![(4, 2), (5, 5)];
        b.rx = vec![(5, 5), (4, 2)];
        a.rx = vec![(4, 2), (6, 6)];
        b.tx = vec![(6, 6), (4, 2)];
        assert_eq!(trade_vt_swap_ok(&a, &b), Err("swap_mismatch"));
        b.tx = vec![(6, 6)];
        a.rx = vec![(6, 6)];
        assert_eq!(trade_vt_swap_ok(&a, &b), Ok(()));
    }

    /// W935: content refusals are answered in-band, protocol violations reject.
    #[test]
    fn w935_refusals_in_band_or_reject() {
        use crate::campaign_core::hangar::TradeRefusal;
        for r in [TradeRefusal::NotOwned, TradeRefusal::Empty, TradeRefusal::UnknownValue, TradeRefusal::Values, TradeRefusal::Hangar] {
            assert!(trade_refusal_in_band(r.as_str()), "{}", r.as_str());
        }
        for why in ["item_other_side", "item_side_change", "item_not_owned", "partner_gone", "partner_timeout"] {
            assert!(trade_refusal_in_band(why), "{why}");
        }
        for why in [
            "unknown_token", "token_used", "not_a_party", "same_identity", "no_faction", "partner_mismatch",
            "too_many_vts", "duplicate_vt", "database", "no_pilot",
        ] {
            assert!(!trade_refusal_in_band(why), "{why}");
        }
        assert_ne!(TRADE_REFUSED, 0);
        assert_ne!(TRADE_REFUSED, 4, "4 is the game's delay status (0x304B follows)");
    }

    #[test]
    fn tokens_are_never_zero_and_differ() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..10_000 {
            let t = trade_token_next();
            assert_ne!(t, 0);
            assert!(seen.insert(t), "token repeated");
        }
    }

    #[test]
    fn names_compare_like_the_game_pads_them() {
        assert_eq!(trade_name("AAA             "), "aaa");
        assert_eq!(trade_name("Bbb\0"), "bbb");
        assert_ne!(trade_name("AAA"), trade_name("AAB"));
    }

    #[test]
    fn only_issuer_and_named_partner_may_use_a_token() {
        let t = info(1, "AAA", "BBB");
        assert!(trade_token_admits(&t, &side(1, "AAA", "BBB ")));
        assert!(trade_token_admits(&t, &side(2, "BBB", "AAA")));
        assert!(!trade_token_admits(&t, &side(1, "AAA", "CCC")), "issuer naming someone else");
        assert!(!trade_token_admits(&t, &side(3, "CCC", "AAA")), "third pilot");
        assert!(!trade_token_admits(&t, &side(2, "BBB", "DDD")), "partner naming someone else");
    }

    #[test]
    fn a_trade_needs_two_identities_naming_each_other() {
        assert!(trade_pair_ok(&side(1, "AAA", "BBB"), &side(2, "BBB", "AAA")).is_ok());
        assert_eq!(trade_pair_ok(&side(1, "AAA", "BBB"), &side(1, "BBB", "AAA")), Err("same_identity"));
        assert_eq!(trade_pair_ok(&side(1, "AAA", "BBB"), &side(2, "BBB", "CCC")), Err("partner_mismatch"));
        let mut none = side(2, "BBB", "AAA");
        none.faction = Faction::None;
        assert_eq!(trade_pair_ok(&side(1, "AAA", "BBB"), &none), Err("no_faction"));
    }

    #[test]
    fn both_sides_must_report_the_same_swap() {
        let mut a = side(1, "AAA", "BBB");
        let mut b = side(2, "BBB", "AAA");
        a.tx = vec![(0, 7), (2, 9)];
        a.rx = vec![(5, 1)];
        b.tx = vec![(5, 1)];
        b.rx = vec![(2, 9), (0, 7)];
        assert!(trade_vt_swap_ok(&a, &b).is_ok());
        // A one-sided claim (the upstream hole): B says it receives a VT nobody gives.
        b.rx.push((3, 3));
        assert_eq!(trade_vt_swap_ok(&a, &b), Err("swap_mismatch"));
        b.rx.pop();
        a.tx.push((0, 7));
        b.rx.push((0, 7));
        assert_eq!(trade_vt_swap_ok(&a, &b), Err("duplicate_vt"));
        a.tx = (0..17).map(|i| (0, i)).collect();
        assert_eq!(trade_vt_swap_ok(&a, &b), Err("too_many_vts"));
    }

    #[test]
    fn rendezvous_pairs_issuer_and_partner_once() {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let token = trade_token_issue(Uuid::from_u128(11), "AAA", "BBB").await.unwrap();
            // A stranger cannot join, the partner can; a second use is refused.
            assert!(matches!(trade_meet(TradeType::VtList, token, side(13, "CCC", "AAA")).await, Err(TradeFail { why: "not_a_party", .. })));
            let Ok(TradeMeet::First(wait)) = trade_meet(TradeType::VtList, token, side(11, "AAA", "BBB")).await else {
                panic!("issuer arrives first")
            };
            let Ok(TradeMeet::Second(other, done)) = trade_meet(TradeType::VtList, token, side(12, "BBB", "AAA")).await
            else {
                panic!("partner arrives second")
            };
            assert_eq!(other.xuid, Uuid::from_u128(11));
            done.send(Ok(())).unwrap();
            assert_eq!(wait.await.unwrap(), Ok(()));
            assert!(matches!(trade_meet(TradeType::VtList, token, side(11, "AAA", "BBB")).await, Err(TradeFail { why: "token_used", .. })));

            // The same identity on a second connection is no partner.
            let token = trade_token_issue(Uuid::from_u128(21), "DDD", "EEE").await.unwrap();
            let Ok(TradeMeet::First(wait)) = trade_meet(TradeType::UserInfo, token, side(21, "DDD", "EEE")).await
            else {
                panic!("issuer arrives first")
            };
            assert!(trade_meet(TradeType::UserInfo, token, side(21, "DDD", "EEE")).await.is_err());
            assert_eq!(wait.await.unwrap(), Err(TradeFail::by("same_identity", Uuid::from_u128(21))));

            // Token 0 ("no token" for the game) and unknown tokens are refused; no token for oneself.
            assert!(matches!(trade_meet(TradeType::UserInfo, 0, side(21, "DDD", "EEE")).await, Err(TradeFail { why: "unknown_token", .. })));
            assert!(trade_token_issue(Uuid::from_u128(31), "FFF", "fff ").await.is_none());
        });
    }

    /// W941 S1: a protocol violation ends only the session of its author;
    /// the other side is answered in-band. Content refusals: the same answer
    /// on both sides; a database error rejects both.
    #[test]
    fn w941_violation_rejects_only_its_author() {
        let (me, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert!(trade_fail_answer(me, TradeFail::by("swap_mismatch", me)).is_err());
        assert_eq!(trade_fail_answer(other, TradeFail::by("swap_mismatch", me)).unwrap(), "partner_refused");
        assert_eq!(trade_fail_answer(me, TradeFail::content("vt_for_vt_only")).unwrap(), "vt_for_vt_only");
        assert!(trade_fail_answer(me, TradeFail::content("database")).is_err());
        for why in ["vt_list_full", "vt_part_mismatch", "vt_after_pilot_part"] {
            assert!(trade_refusal_in_band(why), "{why}");
        }
        // K1: every in-band reason has its own audit outcome.
        for why in [
            "item_other_side", "item_side_change", "item_not_owned", "vt_not_owned", "vt_for_vt_only", "value_unknown",
            "values_apart", "hangar_full", "garage_full", "partner_gone", "partner_timeout", "partner_refused",
            "vt_list_full", "vt_part_mismatch", "vt_after_pilot_part", "swap_mismatch", "token_expired",
        ] {
            assert!(trade_refusal_in_band(why) || why == "partner_refused", "{why}");
            assert_eq!(trade_refused_outcome(Some(why)), format!("refused:{why}"));
        }
        assert_eq!(trade_refused_outcome(None), "refused");
        // A list broken on its own is its sender's fault.
        let mut a = side(1, "AAA", "BBB");
        let mut b = side(2, "BBB", "AAA");
        a.tx = vec![(0, 7), (0, 7)];
        b.rx = vec![(0, 7), (0, 7)];
        assert_eq!(trade_vt_swap_check(&a, &b), Err(TradeFail::by("duplicate_vt", me)));
        a.tx = vec![(0, 7)];
        b.rx = vec![(0, 8)];
        // W935 Nachtrag 3 (N3): a disagreement is nobody's fault, both sides
        // get status 1 (the honest one stays in the session).
        assert_eq!(trade_vt_swap_check(&a, &b), Err(TradeFail::content("swap_mismatch")));
        assert_eq!(trade_vt_swap_check(&b, &a), Err(TradeFail::content("swap_mismatch")));
        for who in [me, other] {
            assert_eq!(trade_fail_answer(who, TradeFail::content("swap_mismatch")).unwrap(), "swap_mismatch");
        }
        b.tx = (0..17).map(|i| (1, i)).collect();
        assert_eq!(trade_vt_swap_check(&a, &b), Err(TradeFail::by("too_many_vts", other)));
    }

    /// W941 M2: the VT list of a pilot record and what a side received.
    #[test]
    fn w941_pilot_vt_list() {
        let mut p = [0u8; PILOT_DATA_LENGTH as usize];
        let put = |p: &mut [u8], slot: usize, t: u8, serial: u32| {
            let o = PILOT_VT_OFFSET + slot * 8;
            p[o] = 1;
            p[o + 1] = t;
            p[o + 4..o + 8].copy_from_slice(&serial.to_le_bytes());
        };
        put(&mut p, 0, 3, 1000);
        put(&mut p, 2, 7, 0x0102_0304);
        p[PILOT_VT_OFFSET + 8] = 0; // slot 1 cleared (given away)
        let (vts, full) = pilot_vts(&p);
        assert_eq!(vts, vec![(3, 1000), (7, 0x0102_0304)]);
        assert!(!full);
        for slot in 0..PILOT_VT_SLOTS {
            put(&mut p, slot, 1, slot as u32);
        }
        assert!(pilot_vts(&p).1);
        // The item counters follow the VT list (+0x21C) and are no VT.
        assert_eq!(PILOT_VT_OFFSET + PILOT_VT_SLOTS * 8, crate::campaign_core::items::ITEM_OFFSET);
        // W935 Nachtrag 3 (N1): received is what the record holds more often
        // than the own garage; the stored record plays no part.
        let after = [(3, 1), (4, 2), (5, 3)];
        assert_eq!(pilot_vts_received(&after, &[(3, 1), (4, 2)]), vec![(5, 3)]);
        assert!(pilot_vts_received(&after, &after).is_empty());
        assert!(pilot_vts_received(&[], &after).is_empty(), "VTs given away are no VT received");
    }

    /// W935 Nachtrag 3 (N1): the attack of W943. The cheater offers a VT with
    /// the serial of one in the victim's stored record (the victim's own
    /// offered VT, or one handed over by market or hangar since the last
    /// save); the VT part must still be seen.
    #[test]
    fn w935_n1_vt_part_not_hidden_by_stored_serial() {
        // Victim's garage: (3, 1) and (4, 2). It offers (4, 2) and receives
        // the cheater's VT carrying the same id (4, 2): the game clears its
        // own slot and puts the received one in.
        let garage = [(3, 1), (4, 2)];
        assert_eq!(pilot_vts_received(&[(3, 1), (4, 2)], &garage), Vec::<(VTID, u32)>::new(), "a VT swap the same id cannot be told apart");
        // The victim keeps its VT (items for a VT, no VT given): the record
        // holds (4, 2) twice; the duplicate is received.
        assert_eq!(pilot_vts_received(&[(3, 1), (4, 2), (4, 2)], &garage), vec![(4, 2)]);
        // Market/hangar: (9, 9) was handed over since the last save (still in
        // the stored record, no longer in the garage); the cheater gives a VT
        // with that id: received.
        assert_eq!(pilot_vts_received(&[(3, 1), (4, 2), (9, 9)], &garage), vec![(9, 9)]);
        // An honest received VT next to a duplicate one.
        assert_eq!(pilot_vts_received(&[(3, 1), (3, 1), (8, 8), (4, 2)], &garage), vec![(3, 1), (8, 8)]);
        // A false alarm (the game lists a VT the garage no longer holds) is
        // seen as a VT part: the trade is refused, nothing booked.
        assert_eq!(pilot_vts_received(&[(3, 1)], &[]), vec![(3, 1)]);
    }

    /// W941 M2: giving items or supply points is seen against the stored record.
    #[test]
    fn w941_pilot_gives_items_or_sp() {
        let before = [0u8; PILOT_DATA_LENGTH as usize];
        let mut b = before;
        b[crate::campaign_core::items::ITEM_OFFSET + 4] = 3;
        let mut a = b;
        assert!(!pilot_gives(Some(&b), &a));
        a[crate::campaign_core::items::ITEM_OFFSET + 4] = 2;
        assert!(pilot_gives(Some(&b), &a));
        let mut a = b;
        crate::campaign_core::checks::set_sp(&mut a, 0);
        let mut b2 = b;
        crate::campaign_core::checks::set_sp(&mut b2, 500);
        assert!(pilot_gives(Some(&b2), &a));
        assert!(!pilot_gives(Some(&a), &b2));
        assert!(!pilot_gives(None, &a));
    }
}
