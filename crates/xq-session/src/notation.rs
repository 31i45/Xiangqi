//! 棋谱文本格式的导出与严格导入。
//!
//! 导出格式为类 PGN 的纯文本：
//!
//! ```text
//! [Event "测试赛"]
//! [Red "红方"]
//! [Black "黑方"]
//! [Date "2026.11.28"]
//! [FEN "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1"]
//! [Result "*"]
//!
//! 1. a3a4 a9a8
//! 2. b2b3
//! ```
//!
//! 首手由初始局面的走子方决定：红先时每行先红后黑，黑先时首行形如
//! `1. ... a9a8`。导入时校验头字段、着法编号、`...` 标记与每一步的合法性；
//! 记录本身不保存胜负，因此 `[Result]` 只校验取值，不与终局状态比对。

use xq_core::{Color, Move, PieceKind, Position, Square, Status, parse_xiangqi_fen};

use crate::error::SessionError;
use crate::record::{GameMetadata, GameRecord};

/// 头字段数量。
const HEADER_COUNT: usize = 6;

/// 把一局棋谱转换为标准中文记谱；任一步无法解析时返回错误。
pub fn chinese_record_lines(record: &GameRecord) -> Result<Vec<String>, SessionError> {
    let mut position = record.initial_position()?;
    let mut lines = Vec::with_capacity(record.moves.len());
    for (index, text) in record.moves.iter().enumerate() {
        let mv = text.parse::<Move>().map_err(|err| {
            SessionError::Parse(format!("第 {index} 手着法 `{text}` 无法解析：{err}"))
        })?;
        lines.push(chinese_move(&position, mv));
        position
            .make_move(mv)
            .map_err(|err| SessionError::IllegalMove {
                ply: index,
                mv: text.clone(),
                reason: err.to_string(),
            })?;
    }
    Ok(lines)
}

/// 按标准中文记谱描述一步棋（车二平五、马八进七等）。
#[must_use]
pub fn chinese_move(position: &Position, mv: Move) -> String {
    let Some(piece) = position.board().get(mv.from) else {
        return format!("{}{}", mv.from, mv.to);
    };
    let name = piece.symbol();
    let prefix = disambiguation_prefix(position, piece.color, piece.kind, mv.from);
    let target = file_number(piece.color, mv.to.file);
    let from_number = file_number(piece.color, mv.from.file);

    let straight = matches!(
        piece.kind,
        PieceKind::King | PieceKind::Chariot | PieceKind::Cannon | PieceKind::Pawn
    );
    let body = if straight && mv.from.file == mv.to.file {
        let forward = if piece.color == Color::Red {
            mv.to.rank > mv.from.rank
        } else {
            mv.to.rank < mv.from.rank
        };
        let arrow = if forward { "进" } else { "退" };
        let distance = u32::from(mv.from.rank.abs_diff(mv.to.rank));
        format!("{arrow}{}", chinese_number(distance))
    } else if straight && mv.from.rank == mv.to.rank {
        format!("平{}", chinese_number(target))
    } else {
        let forward = if piece.color == Color::Red {
            mv.to.rank > mv.from.rank
        } else {
            mv.to.rank < mv.from.rank
        };
        let arrow = if forward { "进" } else { "退" };
        // 马/相/仕等斜行走子：进/退后接目标路数。
        format!("{arrow}{}", chinese_number(target))
    };

    let head = match prefix {
        Some(prefix) => format!("{prefix}{name}"),
        None => format!("{name}{}", chinese_number(from_number)),
    };
    format!("{head}{body}")
}

/// 同线同种子力需要「前/中/后」消歧。
fn disambiguation_prefix(
    position: &Position,
    color: Color,
    kind: PieceKind,
    from: Square,
) -> Option<&'static str> {
    let mut ranks: Vec<u8> = position
        .board()
        .pieces()
        .filter(|(square, piece)| {
            square.file == from.file && piece.color == color && piece.kind == kind
        })
        .map(|(square, _)| square.rank)
        .collect();
    if ranks.len() < 2 {
        return None;
    }
    // 红方「前」是更靠近黑方的高行，黑方相反。
    if color == Color::Red {
        ranks.sort_unstable_by(|a, b| b.cmp(a));
    } else {
        ranks.sort_unstable();
    }
    let index = ranks.iter().position(|rank| *rank == from.rank)?;
    Some(match (ranks.len(), index) {
        (_, 0) => "前",
        (_, i) if i + 1 == ranks.len() => "后",
        (3, 1) => "中",
        (_, i) => match i {
            1 => "二",
            2 => "三",
            _ => "四",
        },
    })
}

/// 路数：红方从右到左 1–9，黑方从左到右 1–9。
fn file_number(color: Color, file: u8) -> u32 {
    match color {
        Color::Red => u32::from(9 - file),
        Color::Black => u32::from(file) + 1,
    }
}

/// 1–9 的中文数字；其他值退化为阿拉伯数字。
fn chinese_number(value: u32) -> String {
    const DIGITS: [&str; 9] = ["一", "二", "三", "四", "五", "六", "七", "八", "九"];
    DIGITS
        .get(value.saturating_sub(1) as usize)
        .map_or_else(|| value.to_string(), |digit| (*digit).to_string())
}

/// 导出棋谱文本；即使记录内部不一致也返回可展示文本，不 panic。
pub(crate) fn export_record(record: &GameRecord) -> String {
    export_record_with_result(record, None)
}

/// 导出棋谱文本，并可用 `forced` 覆盖 `[Result]`。
///
/// `forced` 为空时按棋谱末尾局面的基础状态推导结果。
pub(crate) fn export_record_with_result(record: &GameRecord, forced: Option<&str>) -> String {
    let initial = parse_xiangqi_fen(&record.initial_fen).ok();
    let derived = record
        .position_at(record.moves.len())
        .ok()
        .map(|position| result_text(position.status()));
    let result = forced
        .or(record.result.as_deref())
        .or(derived)
        .unwrap_or("*");

    let mut out = String::new();
    push_header(
        &mut out,
        "Event",
        record.metadata.event.as_deref().unwrap_or(""),
    );
    push_header(
        &mut out,
        "Red",
        record.metadata.red.as_deref().unwrap_or(""),
    );
    push_header(
        &mut out,
        "Black",
        record.metadata.black.as_deref().unwrap_or(""),
    );
    push_header(
        &mut out,
        "Date",
        record.metadata.date.as_deref().unwrap_or(""),
    );
    push_header(&mut out, "FEN", &record.initial_fen);
    push_header(&mut out, "Result", result);
    out.push('\n');

    match initial {
        Some(initial) => append_moves(&mut out, initial, &record.moves),
        // 初始 FEN 非法时仍输出着法原文，导入会因 FEN 错误而拒绝。
        None => {
            if !record.moves.is_empty() {
                out.push_str(&record.moves.join(" "));
                out.push('\n');
            }
        }
    }

    out
}

/// 严格解析棋谱文本。
pub(crate) fn import_record(text: &str) -> Result<GameRecord, SessionError> {
    let mut headers = Headers::default();
    let mut move_lines: Vec<(usize, &str)> = Vec::new();
    let mut in_moves = false;

    for (offset, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if !in_moves && line.starts_with('[') {
            headers.apply(offset + 1, line)?;
        } else {
            in_moves = true;
            move_lines.push((offset + 1, line));
        }
    }

    let initial = headers.position()?;
    let initial_fen = headers.fen.clone().unwrap_or_else(|| initial.to_fen());
    let metadata = GameMetadata {
        red: headers.red,
        black: headers.black,
        event: headers.event,
        date: headers.date,
    };
    let result = headers.result;

    let mut position = initial;
    let mut moves: Vec<String> = Vec::new();

    for (line_no, line) in move_lines {
        let mut tokens = line.split_whitespace();
        let Some(number_token) = tokens.next() else {
            continue;
        };
        let Some(number) = parse_move_number(number_token) else {
            return Err(parse_error(
                line_no,
                format!("着法编号 `{number_token}` 非法"),
            ));
        };
        let expected = position.fullmove_number();
        if number != expected {
            return Err(parse_error(
                line_no,
                format!("着法编号应为 `{expected}.`，实际为 `{number_token}`"),
            ));
        }

        let mut moves_on_line = 0usize;
        let mut round_closed = false;
        let mut require_ellipsis = position.side_to_move() == Color::Black;

        for token in tokens {
            if round_closed {
                return Err(parse_error(
                    line_no,
                    format!("着法编号 `{number_token}` 所在行包含过多着法"),
                ));
            }
            if token == "..." {
                if !require_ellipsis {
                    return Err(parse_error(line_no, "`...` 只能出现在黑方先手的回合"));
                }
                require_ellipsis = false;
                continue;
            }
            if require_ellipsis {
                return Err(parse_error(line_no, "黑方先手的回合必须以 `...` 开头"));
            }

            let mv = token
                .parse::<Move>()
                .map_err(|err| parse_error(line_no, format!("着法 `{token}` 无法解析：{err}")))?;
            position
                .make_move(mv)
                .map_err(|err| SessionError::IllegalMove {
                    ply: moves.len(),
                    mv: token.to_string(),
                    reason: err.to_string(),
                })?;
            moves.push(mv.to_string());
            moves_on_line += 1;
            if position.side_to_move() == Color::Red {
                round_closed = true;
            }
        }

        if moves_on_line == 0 {
            return Err(parse_error(
                line_no,
                format!("着法编号 `{number_token}` 后没有着法"),
            ));
        }
    }

    Ok(GameRecord {
        initial_fen,
        metadata,
        moves,
        result,
    })
}

/// 解析后的头字段。
#[derive(Default)]
struct Headers {
    event: Option<String>,
    red: Option<String>,
    black: Option<String>,
    date: Option<String>,
    fen: Option<String>,
    result: Option<String>,
    seen: [bool; HEADER_COUNT],
}

impl Headers {
    fn apply(&mut self, line_no: usize, line: &str) -> Result<(), SessionError> {
        if !line.starts_with('[') || !line.ends_with(']') {
            return Err(parse_error(
                line_no,
                format!("头字段 `{line}` 必须以 `[` 开头并以 `]` 结尾"),
            ));
        }
        let inner = line[1..line.len() - 1].trim();
        let mut parts = inner.splitn(2, char::is_whitespace);
        let key = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();

        if rest.len() < 2 || !rest.starts_with('"') || !rest.ends_with('"') {
            return Err(parse_error(
                line_no,
                format!("头字段 `{key}` 的值必须用双引号包裹"),
            ));
        }
        let value = unescape_header(&rest[1..rest.len() - 1])
            .map_err(|message| parse_error(line_no, message))?;

        let index =
            header_index(key).ok_or_else(|| parse_error(line_no, format!("未知头字段 `{key}`")))?;
        if self.seen[index] {
            return Err(parse_error(line_no, format!("头字段 `{key}` 重复出现")));
        }
        self.seen[index] = true;

        match index {
            0 => self.event = non_empty(value),
            1 => self.red = non_empty(value),
            2 => self.black = non_empty(value),
            3 => self.date = non_empty(value),
            4 => {
                if value.is_empty() {
                    return Err(parse_error(line_no, "FEN 头字段不能为空"));
                }
                self.fen = Some(value);
            }
            5 => {
                if !matches!(value.as_str(), "1-0" | "0-1" | "1/2-1/2" | "*") {
                    return Err(parse_error(line_no, format!("Result 值 `{value}` 非法")));
                }
                self.result = (value != "*").then_some(value);
            }
            _ => return Err(parse_error(line_no, format!("未知头字段 `{key}`"))),
        }

        Ok(())
    }

    fn position(&self) -> Result<Position, SessionError> {
        match self.fen.as_deref() {
            Some(fen) => parse_xiangqi_fen(fen).map_err(SessionError::Fen),
            None => Ok(Position::startpos()),
        }
    }
}

fn header_index(key: &str) -> Option<usize> {
    match key {
        "Event" => Some(0),
        "Red" => Some(1),
        "Black" => Some(2),
        "Date" => Some(3),
        "FEN" => Some(4),
        "Result" => Some(5),
        _ => None,
    }
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

/// 把着法按回合分行；首手由初始局面的走子方决定。
fn append_moves(out: &mut String, initial: Position, moves: &[String]) {
    let mut index = 0usize;
    let mut fullmove = initial.fullmove_number();

    if initial.side_to_move() == Color::Black && index < moves.len() {
        out.push_str(&format!("{fullmove}. ... {}\n", moves[index]));
        index += 1;
        fullmove += 1;
    }

    while index < moves.len() {
        out.push_str(&format!("{fullmove}. {}", moves[index]));
        index += 1;
        if index < moves.len() {
            out.push(' ');
            out.push_str(&moves[index]);
            index += 1;
        }
        out.push('\n');
        fullmove += 1;
    }
}

fn push_header(out: &mut String, key: &str, value: &str) {
    out.push('[');
    out.push_str(key);
    out.push_str(" \"");
    out.push_str(&escape_header(value));
    out.push_str("\"]\n");
}

fn escape_header(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_header(value: &str) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => return Err(format!("非法转义 `\\{other}`")),
            None => return Err("头字段以孤立的反斜杠结尾".to_string()),
        }
    }
    Ok(out)
}

fn parse_move_number(token: &str) -> Option<u32> {
    let digits = token.strip_suffix('.')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

pub(crate) fn result_text(status: Status) -> &'static str {
    match status {
        Status::Checkmate { winner }
        | Status::Stalemate { winner }
        | Status::Forfeit { winner, .. } => match winner {
            Color::Red => "1-0",
            Color::Black => "0-1",
        },
        Status::Draw { .. } => "1/2-1/2",
        Status::Ongoing | Status::Check => "*",
    }
}

fn parse_error(line_no: usize, message: impl Into<String>) -> SessionError {
    SessionError::Parse(format!("第 {line_no} 行{}", message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xq_core::{START_FEN, parse_xiangqi_fen};

    fn legal_sequence(initial: Position, count: usize) -> Vec<Move> {
        let mut position = initial;
        let mut moves = Vec::new();
        for _ in 0..count {
            let mv = position.legal_moves()[0];
            position.make_move(mv).expect("动态选择的着法必须合法");
            moves.push(mv);
        }
        moves
    }

    fn record_with(initial: Position, count: usize) -> GameRecord {
        let moves = legal_sequence(initial, count);
        let mut record = GameRecord::new(initial);
        for mv in moves {
            record.push(mv);
        }
        record
    }

    #[test]
    fn red_to_move_export_uses_round_lines() {
        let record = record_with(Position::startpos(), 3);
        let text = record.export_text();
        assert!(text.contains(&format!("1. {} {}", record.moves[0], record.moves[1])));
        assert!(text.contains(&format!("2. {}\n", record.moves[2])));
    }

    #[test]
    fn draw_positions_export_half_point_result() {
        let initial = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/3K5 w - - 0 1").expect("合法 FEN");
        let record = GameRecord::new(initial);
        assert!(record.export_text().contains("[Result \"1/2-1/2\"]"));
    }

    #[test]
    fn result_text_reports_forfeit_and_threefold_draw() {
        assert_eq!(
            result_text(Status::Forfeit {
                winner: Color::Red,
                reason: xq_core::ForfeitReason::PerpetualCheck
            }),
            "1-0"
        );
        assert_eq!(
            result_text(Status::Forfeit {
                winner: Color::Black,
                reason: xq_core::ForfeitReason::PerpetualCheck
            }),
            "0-1"
        );
        assert_eq!(
            result_text(Status::Draw {
                reason: xq_core::DrawReason::ThreefoldRepetition
            }),
            "1/2-1/2"
        );
        assert_eq!(
            result_text(Status::Forfeit {
                winner: Color::Red,
                reason: xq_core::ForfeitReason::PerpetualChase
            }),
            "1-0"
        );
        assert_eq!(
            result_text(Status::Forfeit {
                winner: Color::Black,
                reason: xq_core::ForfeitReason::PerpetualCheckAndChase
            }),
            "0-1"
        );
        assert_eq!(
            result_text(Status::Draw {
                reason: xq_core::DrawReason::MutualProhibitedMoves
            }),
            "1/2-1/2"
        );
    }

    #[test]
    fn result_text_reports_mate_threat_forfeits_and_agreement_draws() {
        for reason in [
            xq_core::ForfeitReason::PerpetualMateThreat,
            xq_core::ForfeitReason::PerpetualCheckAndMateThreat,
            xq_core::ForfeitReason::PerpetualMateThreatAndChase,
        ] {
            assert_eq!(
                result_text(Status::Forfeit {
                    winner: Color::Red,
                    reason
                }),
                "1-0",
                "{reason:?} 红胜应导出 1-0"
            );
            assert_eq!(
                result_text(Status::Forfeit {
                    winner: Color::Black,
                    reason
                }),
                "0-1",
                "{reason:?} 黑胜应导出 0-1"
            );
        }

        for reason in [
            xq_core::DrawReason::MutualProhibitedMoves,
            xq_core::DrawReason::Agreement,
        ] {
            assert_eq!(
                result_text(Status::Draw { reason }),
                "1/2-1/2",
                "{reason:?} 应导出和棋结果"
            );
        }
    }

    #[test]
    fn black_to_move_export_marks_ellipsis() {
        let fen = "3k5/9/9/9/9/9/9/9/9/4K4 b - - 1 1";
        let initial = parse_xiangqi_fen(fen).expect("自定义 FEN 合法");
        let record = record_with(initial, 3);
        let text = record.export_text();
        assert!(text.contains(&format!("1. ... {}\n", record.moves[0])));
        assert!(text.contains(&format!("2. {} {}\n", record.moves[1], record.moves[2])));
    }

    #[test]
    fn import_without_headers_defaults_to_startpos() {
        let record = GameRecord::import_text("1. a3a4 a9a8\n").expect("缺省头字段可导入");
        assert_eq!(record.initial_fen, START_FEN);
        assert_eq!(record.moves, ["a3a4", "a9a8"]);
        assert_eq!(record.metadata, GameMetadata::default());
    }

    #[test]
    fn rejects_unknown_and_malformed_headers() {
        assert!(matches!(
            GameRecord::import_text("[Foo \"x\"]\n"),
            Err(SessionError::Parse(_))
        ));
        assert!(matches!(
            GameRecord::import_text("[Event unquoted]\n"),
            Err(SessionError::Parse(_))
        ));
        assert!(matches!(
            GameRecord::import_text("[Event \"a\"]\n[Event \"b\"]\n"),
            Err(SessionError::Parse(_))
        ));
        assert!(matches!(
            GameRecord::import_text("[Result \"win\"]\n"),
            Err(SessionError::Parse(_))
        ));
    }

    #[test]
    fn rejects_bad_move_tokens_and_illegal_moves() {
        assert!(matches!(
            GameRecord::import_text("1. zzzz\n"),
            Err(SessionError::Parse(_))
        ));
        assert!(matches!(
            GameRecord::import_text("1. a3a2\n"),
            Err(SessionError::IllegalMove { ply: 0, .. })
        ));
        assert!(matches!(
            GameRecord::import_text("1. a3a4 a9a8\n3. b2b3\n"),
            Err(SessionError::Parse(_))
        ));
        assert!(matches!(
            GameRecord::import_text("1. ... a3a4\n"),
            Err(SessionError::Parse(_))
        ));
    }

    #[test]
    fn rejects_bad_fen_header() {
        assert!(matches!(
            GameRecord::import_text("[FEN \"bad fen\"]\n"),
            Err(SessionError::Fen(_))
        ));
        assert!(matches!(
            GameRecord::import_text("[FEN \"\"]\n"),
            Err(SessionError::Parse(_))
        ));
    }

    #[test]
    fn header_escaping_roundtrips() {
        let mut record = record_with(Position::startpos(), 1);
        record.metadata = GameMetadata {
            red: Some("红 \"先\"\\手".to_string()),
            black: Some("黑\n方".to_string()),
            event: Some("测试赛\t第一轮".to_string()),
            date: Some("2026.11.28".to_string()),
        };
        let text = record.export_text();
        let imported = GameRecord::import_text(&text).expect("转义后可往返");
        assert_eq!(imported.metadata, record.metadata);
    }

    #[test]
    fn export_import_preserves_declared_result() {
        let mut record = record_with(Position::startpos(), 2);
        record.result = Some("1/2-1/2".to_string());
        let text = record.export_text();
        assert!(text.contains("[Result \"1/2-1/2\"]"));
        let imported = GameRecord::import_text(&text).expect("可往返");
        assert_eq!(imported.result, record.result);
    }

    #[test]
    fn chinese_notation_covers_standard_moves() {
        let start = Position::startpos();
        let cases = [
            ("b0c2", "马八进七"),
            ("a0a1", "车九进一"),
            ("d0e1", "仕六进五"),
            ("c0e2", "相七进五"),
            ("a3a4", "兵九进一"),
        ];
        for (text, expected) in cases {
            let mv = text.parse::<Move>().expect("着法可解析");
            assert_eq!(chinese_move(&start, mv), expected, "{text}");
        }

        let black = parse_xiangqi_fen(
            "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR b - - 0 1",
        )
        .expect("黑先 FEN");
        let mv = "b9c7".parse::<Move>().expect("着法可解析");
        assert_eq!(chinese_move(&black, mv), "马二进三");
    }

    #[test]
    fn chinese_notation_disambiguates_same_file_pieces() {
        let red = parse_xiangqi_fen("4k4/9/9/9/9/9/9/R8/9/R3K4 w - - 0 1").expect("红方双车");
        assert_eq!(chinese_move(&red, "a0a1".parse().unwrap()), "后车进一");
        assert_eq!(chinese_move(&red, "a2a3".parse().unwrap()), "前车进一");

        let black = parse_xiangqi_fen("r3k4/9/r8/9/9/9/9/9/9/3K5 b - - 0 1").expect("黑方双车");
        assert_eq!(chinese_move(&black, "a9a8".parse().unwrap()), "后车进一");
        assert_eq!(chinese_move(&black, "a7a6".parse().unwrap()), "前车进一");
    }
}
