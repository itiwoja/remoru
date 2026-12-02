//! ホスト内で共有する識別子（ULID）の生成。
//!
//! 仕様は docs/design/04_data.md（`repo_id`・`session_id` は ULID）。
//! 外部クレートを足さず、時刻 48bit ＋ 暗号論的乱数 80bit の Crockford Base32（26 文字）を自前で生成する。
//! 同一ミリ秒内では乱数部を単調増加させ、辞書順と生成順が一致するようにする。

use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const MASK_48BIT: u64 = (1u64 << 48) - 1;
const MASK_80BIT: u128 = (1u128 << 80) - 1;

#[derive(Default)]
struct MonotonicState {
    last_ms: u64,
    last_rand: u128,
}

fn state() -> &'static Mutex<MonotonicState> {
    static STATE: OnceLock<Mutex<MonotonicState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(MonotonicState::default()))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_millis() as u64) & MASK_48BIT)
        .unwrap_or(0)
}

fn random_80bit() -> u128 {
    let mut bytes = [0u8; 10];
    getrandom::fill(&mut bytes).expect("OS の暗号論的乱数生成に失敗しました");
    let mut val = 0u128;
    for b in bytes {
        val = (val << 8) | u128::from(b);
    }
    val & MASK_80BIT
}

/// 新しい ULID（Crockford Base32・26 文字・大文字）を生成する。
pub(crate) fn new_ulid() -> String {
    let now_ms = now_epoch_ms();
    let (ts, rand80) = {
        let mut guard = state()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if now_ms > guard.last_ms {
            guard.last_ms = now_ms;
            guard.last_rand = random_80bit();
        } else if guard.last_rand < MASK_80BIT {
            guard.last_rand += 1;
        } else {
            guard.last_ms = (guard.last_ms.wrapping_add(1)) & MASK_48BIT;
            guard.last_rand = random_80bit();
        }
        (guard.last_ms, guard.last_rand)
    };

    encode_ulid(ts, rand80)
}

fn encode_ulid(ts_48bit: u64, rand_80bit: u128) -> String {
    let mut out = [0u8; 26];
    for (i, slot) in out.iter_mut().take(10).enumerate() {
        let shift = (9 - i) * 5;
        let idx = ((ts_48bit >> shift) & 0x1f) as usize;
        *slot = CROCKFORD_ALPHABET[idx];
    }
    for (i, slot) in out.iter_mut().skip(10).enumerate() {
        let shift = (15 - i) * 5;
        let idx = ((rand_80bit >> shift) & 0x1f) as usize;
        *slot = CROCKFORD_ALPHABET[idx];
    }
    // CROCKFORD_ALPHABET は ASCII のみ
    String::from_utf8(out.to_vec()).expect("ULID は常に ASCII")
}
