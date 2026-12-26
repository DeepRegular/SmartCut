//! What a disc of recordings is called, read out of the programmes on it.
//!
//! A recorder shows one line over the list of what a disc holds, and until
//! now this program filled that line in with the channel the first recording
//! came off. That is right for an evening scraped off one channel and wrong
//! for the disc most people make, which is a run of one series: six weeks of
//! the same programme, named after the transponder it arrived on.
//!
//! The name to use is in the recordings, but not by itself. What a broadcast
//! calls a programme is the series, the episode, the episode's own title and
//! a row of marks about the broadcast, run together in one field:
//!
//! ```text
//! [字]アニメA・星降る夜の郵便局　＃03「初めての配達」
//! ```
//!
//! A disc named that is a disc named after one episode of it. What belongs
//! over the list is `星降る夜の郵便局`, which is the part every recording of
//! the series shares -- and where they do not all share one, [`shared`] says
//! so rather than guessing, and the caller names the disc after the moment
//! it was made. So this module takes a name apart: the marks in
//! brackets go, the block a channel puts its animation in goes, and the name
//! is cut where the episode begins -- because everything from the episode
//! number rightwards is about the episode and not about the series.
//!
//! None of it is a standard. ARIB says how the text is coded (see
//! [`crate::arib`]) and says nothing whatever about how a broadcaster is to
//! write an episode number into it, so what is here is the shapes Japanese
//! broadcasts actually use, and a name that fits none of them comes through
//! unchanged. Getting it wrong costs a disc a good title, which somebody can
//! type over -- the field is filled in, not locked -- so this leans towards
//! cutting only where the evidence is plain.

/// The longest text in square brackets that is taken for a mark rather than
/// for part of a name. The marks a listing carries are one or two
/// characters -- `[字]`, `[再]`, `[解]` -- and the longest anyone writes is a
/// classification like `[PG12相当]`.
const MARK_MAX: usize = 8;

/// The counters that make `第三十二X` an episode rather than a season.
///
/// `第2期` and `第2シリーズ` are the series, not a part of it, and a disc of
/// the second season is called after the second season; they are absent
/// from here deliberately. The rest are what programmes number their
/// episodes with, including the ones that number them in their own voice --
/// a monster of the week is a `怪`, a concert programme a `番`.
const EPISODE: [char; 10] = ['話', '回', '幕', '夜', '章', '篇', '編', '部', '怪', '番'];

/// The name the series goes by, out of one recording's name.
///
/// What comes back is never empty for a name that was not, but for one of
/// nothing but separators (`▼`), which names no series and leaves the disc to
/// [`shared`]'s caller: a name this can find nothing to cut is its own answer.
pub fn of(name: &str) -> String {
    read(name, false)
}

/// [`of`], or with `keep_bracket` the same name read with a closing `「…」`
/// kept where nothing numbered the episode -- the other reading of a name
/// such as `枠「X」`, which is a block and its series as often as a series
/// and an episode's title. See [`shared`] for when that one is taken.
fn read(name: &str, keep_bracket: bool) -> String {
    let text = without_marks(name);
    let text = without_block(&text);
    // The episode's own title in brackets only where nothing numbered the
    // episode: where something did, what came after the number has gone
    // with it, and brackets in front of the number are the series' own
    // (`アニメ枠「X」 #04` is X, not `アニメ枠`).
    let cut = before_episode(&text);
    let text = if cut == text && !keep_bracket {
        without_subtitle(&cut)
    } else {
        cut
    };
    let text = without_trailing_labels(&text);
    if text.is_empty() {
        tidy(name)
    } else {
        text
    }
}

/// What to call a disc holding these recordings, or `None` where they do not
/// all say the same thing.
///
/// Every recording of one series answers [`of`] with the same text, and that
/// text is the disc's. Anything else has no name of its own to find: four
/// unrelated programmes plainly, and two seasons of one programme just as
/// much -- the season is part of the series' name, and a disc holding both
/// is not a disc of either. The caller names those after the moment the
/// disc was made instead, which is a true thing to say about a disc when
/// there is nothing else true to say.
///
/// This did once cut a mixture back to what the names had in common, and it
/// is the sort of guess that goes wrong quietly: a disc of six programmes
/// labelled with the first of them reads, in a recorder's list, exactly like
/// a disc of six episodes of that one.
///
/// Compared as written in either width: one listing writes `第3期` where the
/// next writes `第３期`, and they are one season. And where the names still
/// differ, once more with a bare number taken for the episode
/// ([`before_bare_number`]): only then, because a number on its own is a
/// title's as often as an episode's, and it is the names differing at that
/// number and nowhere else that says which it is here.
///
/// And last, a name with nothing numbering it that ends in `「…」` read the
/// other way, with the bracket kept, where that reading is what another
/// recording on the disc is called: `枠「X」` beside `枠「X」 #43「…」` is a
/// block and its series and not `枠` -- the numbered one says so. Only
/// then: on its own, or beside names that say nothing about it, `X「Y」` is
/// a series and an episode's title as often, and is read as [`of`] reads it.
pub fn shared<S: AsRef<str>>(names: &[S]) -> Option<String> {
    let key = |t: &str| t.chars().map(fold).collect::<String>();
    let alike = |titles: &[String]| {
        let first = titles.first()?;
        titles.iter().all(|t| key(t) == key(first)).then(|| first.clone())
    };
    let looser = |titles: &[String]| {
        if titles.len() < 2 {
            return None;
        }
        let looser: Vec<String> = titles.iter().map(|t| before_bare_number(t)).collect();
        // Not where the number stood inside the series' own brackets
        // (`枠「X 18 Y」 2`): that cut leaves half a pair on the disc. Any
        // pair a title is written in, `『X 18 Y』` and `（X 18 Y）` as well.
        let open = |t: &String| {
            let folded: Vec<char> = t.chars().map(fold).collect();
            let count = |c: char| folded.iter().filter(|&&f| f == c).count();
            [('「', '」'), ('『', '』'), ('(', ')'), ('【', '】'), ('《', '》'), ('〈', '〉'), ('〔', '〕')]
                .iter()
                .any(|&(o, c)| count(o) > count(c))
        };
        alike(&looser).filter(|t| !t.is_empty() && !open(t))
    };
    let readings: Vec<(String, String)> = names
        .iter()
        .map(|n| (of(n.as_ref()), read(n.as_ref(), true)))
        .filter(|(t, _)| !t.is_empty())
        .collect();
    let titles: Vec<String> = readings.iter().map(|(t, _)| t.clone()).collect();
    if let Some(one) = alike(&titles).or_else(|| looser(&titles)) {
        return Some(one);
    }
    // The other reading, for a name only where another name reads that way.
    let kept: Vec<String> = readings
        .iter()
        .enumerate()
        .map(|(i, (t, other))| {
            let named = key(other) != key(t)
                && titles
                    .iter()
                    .enumerate()
                    .any(|(j, u)| j != i && key(u) == key(other));
            if named { other.clone() } else { t.clone() }
        })
        .collect();
    if kept == titles {
        return None;
    }
    alike(&kept).or_else(|| looser(&kept))
}

/// The name up to a number standing on its own between spaces, and the one
/// word of Latin letters in front of it where there is one: the episode as a
/// listing writes it when it writes it with nothing around it
/// (`X　１８　無罪の証明`, `X　request　19．`). A name that opens with the
/// number, or has nothing else, is left whole. See [`shared`] for why this is
/// not part of [`of`].
fn before_bare_number(name: &str) -> String {
    let raw: Vec<char> = name.chars().collect();
    let folded: Vec<char> = raw.iter().map(|c| fold(*c)).collect();
    let space = |i: usize| folded.get(i).is_none_or(|c| c.is_whitespace());
    let mut i = 1;
    while i < raw.len() {
        if space(i - 1) && digit(&folded, i) {
            let mut end = i;
            while digit(&folded, end) {
                end += 1;
            }
            if folded.get(end) == Some(&'.') {
                end += 1;
            }
            if space(end) {
                // Back over the spaces, and over one word of letters.
                let mut cut = i;
                while cut > 0 && space(cut - 1) {
                    cut -= 1;
                }
                let word_end = cut;
                while cut > 0 && folded[cut - 1].is_ascii_alphabetic() {
                    cut -= 1;
                }
                if cut == word_end || cut == 0 || !space(cut - 1) {
                    cut = word_end;
                }
                let kept = tidy(&raw[..cut].iter().collect::<String>());
                if !kept.is_empty() {
                    return kept;
                }
            }
            i = end;
        }
        i += 1;
    }
    name.to_string()
}

/// The name with a label in angle brackets taken off the end: what a channel
/// says about this showing rather than the series (`X＜チャンネル初＞`), left
/// standing once the episode number behind it has been cut away. Only at
/// the end and only with a name in front of it, as [`without_block`] takes
/// one only off the front.
///
/// Every such label, and with the separator a label can hang off taken too
/// (`X＜A＞＜B＞`, `X＜A＞・`): taken one at a time and only once, the name
/// that came back still ended in one, and read again gave another answer.
fn without_trailing_labels(name: &str) -> String {
    let mut text = tidy(name);
    loop {
        let next = tidy(&without_trailing_label(&text));
        if next == text {
            return text;
        }
        text = next;
    }
}

fn without_trailing_label(name: &str) -> String {
    let raw: Vec<char> = name.chars().collect();
    let Some(end) = raw.iter().rposition(|c| !fold(*c).is_whitespace()) else {
        return name.to_string();
    };
    if fold(raw[end]) != '>' {
        return name.to_string();
    }
    match raw[..end].iter().rposition(|c| fold(*c) == '<') {
        Some(open) if open > 0 && end - open <= 26 => raw[..open].iter().collect(),
        _ => name.to_string(),
    }
}

/// The name with the marks a listing hangs off it taken out.
///
/// `[字]` and its fellows sit in front of a name as often as behind it, and
/// `【…】` carries either a block's name or an episode's -- neither of which
/// is the series -- so both go wherever they are found, but for a `【…】`
/// written into the middle of a word.
fn without_marks(name: &str) -> String {
    let raw: Vec<char> = name.chars().collect();
    let folded: Vec<char> = raw.iter().map(|c| fold(*c)).collect();
    let mut out = String::new();
    let mut i = 0;
    while i < raw.len() {
        let close = match fold(raw[i]) {
            '[' => Some((']', MARK_MAX)),
            '【' => Some(('】', usize::MAX)),
            _ => None,
        };
        if let Some((close, most)) = close {
            if let Some(end) = raw[i + 1..]
                .iter()
                .take(most.saturating_add(1))
                .position(|c| fold(*c) == close)
            {
                // Except a `【…】` written into the middle of a word, with a
                // letter on both sides of it: that is the title's own
                // (`雨の日は【青い傘】で出かける`), and taking it out
                // leaves a name nobody gave the programme. The marks are one
                // or two characters and never sit between two letters.
                //
                // Nor where the episode starts straight after it: that is
                // a mark of three or more, `X【最終回】第12話`, and the
                // series is `X` as it always was. Nor where the episode is
                // inside it, `X【第1話】決戦`: [`before_episode`] would cut
                // there and leave half a bracket on the name.
                let inside = close == '】'
                    && end > 2
                    && i > 0
                    && raw[i - 1].is_alphanumeric()
                    && raw.get(i + end + 2).is_some_and(|c| c.is_alphanumeric())
                    && !episode_starts(&raw, i + end + 2)
                    && !(i + 1..i + 1 + end).any(|j| episode_at(&raw, &folded, j));
                if !inside {
                    i += end + 2;
                    // A mark between two words leaves one space between
                    // them, not the two it stood between: `X [Re] Y` is
                    // `X Y`, where it was `X  Y` on a disc's list.
                    while out.chars().last().is_some_and(|c| fold(c).is_whitespace())
                        && raw.get(i).is_some_and(|c| fold(*c).is_whitespace())
                    {
                        i += 1;
                    }
                    continue;
                }
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

/// The name with the slot it went out in taken off the front.
///
/// Channels put their animation in a named block and write the block in
/// front of the programme: `＜アニメギルド＞`, `アニメA・`, or plain `アニメ`
/// and a space. Only the front of the name, and only these shapes: `・` is a
/// character titles use themselves, and a rule that cut at the first one
/// would take the title off `シャングリラ・フロンティア`.
fn without_block(name: &str) -> String {
    let mut raw: Vec<char> = name.chars().collect();
    loop {
        // And a hanging `・` or `▼`, which [`tidy`] takes off the front at
        // the end anyway: left here, it hid the block behind it until the
        // name was read a second time.
        while raw.first().is_some_and(|c| matches!(fold(*c), ' ' | '・' | '▼')) {
            raw.remove(0);
        }
        // A block in angle brackets. Long enough to hold a season of a
        // programme's name, and no longer: what this is looking for is a
        // label, and a title that opens with a bracket keeps it.
        if raw.first().is_some_and(|c| fold(*c) == '<') {
            if let Some(end) = raw.iter().take(26).position(|c| fold(*c) == '>') {
                raw.drain(..=end);
                continue;
            }
        }
        // `アニメ`, with the letter that tells one channel's two blocks
        // apart, and then the space or the `・` that ends a label.
        if raw.starts_with(&['ア', 'ニ', 'メ']) {
            let after = if raw.get(3).is_some_and(|c| fold(*c).is_ascii_alphabetic()) {
                4
            } else {
                3
            };
            if raw
                .get(after)
                .is_some_and(|c| matches!(fold(*c), ' ' | '・'))
            {
                raw.drain(..=after);
                continue;
            }
        }
        break;
    }
    raw.into_iter().collect()
}

/// The name up to where the episode begins.
///
/// Everything from the episode number rightwards belongs to the episode: the
/// number, what that episode is called, and often a mark or two. So the
/// earliest of these ends the name.
///
/// * `#3`, `＃03`, `#11-14`, `Season1#16` -- a hash and a digit.
/// * `第7幕`, `第十九章`, `第08話` -- see [`EPISODE`] for what is a season.
/// * `42話`, `最終話` -- the same without the `第`; `全12話`, a whole run.
/// * `(1)`, `（３２）` -- a number in brackets and nothing else in them, so
///   that `(2nd season)` stays.
/// * `ep．６`, `EPISODE　24`.
fn before_episode(name: &str) -> String {
    let raw: Vec<char> = name.chars().collect();
    let folded: Vec<char> = raw.iter().map(|c| fold(*c)).collect();
    for i in 0..raw.len() {
        if episode_at(&raw, &folded, i) {
            // And the bracket the episode was written in: `X（第3話）` is
            // `X` and not `X（`.
            let kept = raw[..i].iter().collect::<String>();
            // Whichever bracket it was: `X＜第3話＞`, `X《第3話》` as well. An
            // angle one only where it opens something: a title drawn with
            // the pair the other way round, `X＞＜`, keeps both -- unless what
            // it opened is closed behind the number, `X＞Y＜第3話＞`.
            let count = |of: &[char], want: char| of.iter().filter(|&&c| c == want).count();
            let (before, behind) = folded.split_at(i);
            let opens = count(before, '<') > count(before, '>')
                || count(behind, '>') > count(behind, '<');
            return closed(kept.trim_end_matches(|c: char| {
                fold(c).is_whitespace()
                    || matches!(fold(c), '(' | '「' | '『' | '[' | '【' | '《' | '〈' | '〔' | '“' | '｢')
                    || fold(c) == '<' && opens
            }));
        }
    }
    name.to_string()
}

/// The name with every bracket it opens closed: an episode numbered inside
/// the series' own bracket, `枠「X　第1回　Y」`, is cut to `枠「X`, and what
/// goes on the disc is `枠「X」`. Not an angle bracket, which a title can hold
/// one of on its own account.
fn closed(name: &str) -> String {
    let mut out = name.to_string();
    let mut open: Vec<char> = Vec::new();
    for c in name.chars() {
        match c {
            '「' => open.push('」'),
            '『' => open.push('』'),
            '（' => open.push('）'),
            '(' => open.push(')'),
            '《' => open.push('》'),
            '〈' => open.push('〉'),
            '〔' => open.push('〕'),
            '｢' => open.push('｣'),
            // A listing that writes the same mark at both ends closes with it.
            '“' => match open.iter().rposition(|&want| want == '”') {
                Some(at) => open.truncate(at),
                None => open.push('”'),
            },
            // Either width closes either: listings mix them. And closing one
            // closes whatever was left open inside it: `『X「Y』` is a slip of
            // the listing's, and not a name with two brackets to add.
            _ => {
                if let Some(at) = open.iter().rposition(|&want| fold(want) == fold(c)) {
                    open.truncate(at);
                }
            }
        }
    }
    out.extend(open.iter().rev());
    out
}

/// Whether one of the shapes [`before_episode`] cuts at begins at `i`.
fn episode_at(raw: &[char], folded: &[char], i: usize) -> bool {
    folded[i] == '#' && digit(folded, i + 1)
        || raw[i] == '第' && counted(raw, i + 1)
        // A whole run sent in one go, `X 全12話一挙放送`: cut at the number
        // alone, the disc was called `X 全`. Not the end of a word (`完全`).
        || raw[i] == '全'
            && (i == 0 || !raw[i - 1].is_alphanumeric())
            && numbers(raw, i + 1).is_some_and(|n| raw.get(n) == Some(&'話'))
        || (digit(folded, i) || raw[i] == '最')
            && numbers(raw, i).is_some_and(|n| raw.get(n) == Some(&'話'))
        || folded[i] == '(' && bracketed_number(folded, i)
        || word(folded, i, "ep")
        || word(folded, i, "episode")
}

/// Whether what begins at `i` reads as the start of an episode, for
/// [`without_marks`] to know a `【…】` in front of it for a mark: the shapes
/// [`before_episode`] cuts at, and the looser ones a mark is followed by --
/// any number, any `第`, `最終…`, `前編` and its fellows. Looser on purpose:
/// all it decides is that the bracket goes, which is what it always did.
fn episode_starts(raw: &[char], i: usize) -> bool {
    let Some(&c) = raw.get(i) else {
        return false;
    };
    let folded: Vec<char> = raw.iter().map(|c| fold(*c)).collect();
    episode_at(raw, &folded, i)
        || digit(&folded, i)
        || "一二三四五六七八九十".contains(c)
        || c == '第'
        || c == '最' && raw.get(i + 1) == Some(&'終')
        || "前中後".contains(c) && raw.get(i + 1).is_some_and(|n| matches!(n, '編' | '篇'))
}

/// The name with the episode's own title taken off the end.
///
/// A programme that numbers its episodes has had them cut off already; this
/// is for the ones that do not, and write what tonight's is about in corner
/// brackets instead. It is only ever the last of them and only at the end,
/// which is where an episode's title goes -- a title with brackets of its
/// own keeps them, because something follows them.
fn without_subtitle(name: &str) -> String {
    let raw: Vec<char> = name.chars().collect();
    let end = raw.iter().rposition(|c| !fold(*c).is_whitespace());
    if end.is_none_or(|end| raw[end] != '」') {
        return name.to_string();
    }
    // The one that closing bracket belongs to, where the title has a pair of
    // its own in it: cut at the last, `X「Y「Z」」` was left as `X「Y`.
    let mut depth = 0i32;
    let own = raw.iter().rposition(|c| {
        depth += i32::from(*c == '」') - i32::from(*c == '「');
        *c == '「' && depth == 0
    });
    match own.or_else(|| raw.iter().rposition(|c| *c == '「')) {
        Some(0) | None => name.to_string(),
        Some(open) => raw[..open].iter().collect(),
    }
}

/// Whether the run of digits or kanji numerals at `i` is followed by one of
/// the counters an episode is numbered with.
fn counted(raw: &[char], i: usize) -> bool {
    numbers(raw, i).is_some_and(|n| raw.get(n).is_some_and(|c| EPISODE.contains(c)))
}

/// Where the number starting at `i` ends, or the second of two where a run
/// of episodes is numbered first to last (`第13～24話`, `1・2話`): read as
/// the one number, the cut fell at the second, and a run went onto a disc
/// as `X 第13～`.
fn numbers(raw: &[char], i: usize) -> Option<usize> {
    let first = numbered(raw, i)?;
    if !raw.get(first).is_some_and(|c| "～〜~‾-－‐–・,，、".contains(*c)) {
        return Some(first);
    }
    let from = first + 1 + usize::from(raw.get(first + 1) == Some(&'第'));
    Some(numbered(raw, from).unwrap_or(first))
}

/// Where the number starting at `i` ends, or `None` where there is not one.
///
/// Both ways of writing one: `08` and `十九`, in either width. `最終` counts
/// as a number, because `最終話` is the last episode and is numbered exactly
/// as plainly as `第12話`.
fn numbered(raw: &[char], i: usize) -> Option<usize> {
    if raw.get(i) == Some(&'最') && raw.get(i + 1) == Some(&'終') {
        return Some(i + 2);
    }
    let end = i + raw[i..]
        .iter()
        .take_while(|c| {
            fold(**c).is_ascii_digit() || "一二三四五六七八九十百零壱参參".contains(**c)
        })
        .count();
    (end > i).then_some(end)
}

fn digit(folded: &[char], i: usize) -> bool {
    folded.get(i).is_some_and(|c| c.is_ascii_digit())
}

/// Whether `(` at `i` opens a bracket holding a number and nothing else.
fn bracketed_number(folded: &[char], i: usize) -> bool {
    let end = match folded[i + 1..].iter().position(|c| *c == ')') {
        Some(end) => i + 1 + end,
        None => return false,
    };
    end > i + 1 && folded[i + 1..end].iter().all(|c| c.is_ascii_digit())
}

/// Whether `word` stands at `i` as a word of its own, with the episode's
/// number after it.
fn word(folded: &[char], i: usize, word: &str) -> bool {
    if i > 0 && folded[i - 1].is_ascii_alphanumeric() {
        return false;
    }
    if !folded[i..].starts_with(&word.chars().collect::<Vec<_>>()) {
        return false;
    }
    let mut j = i + word.chars().count();
    if folded.get(j) == Some(&'.') {
        j += 1;
    }
    while folded.get(j).is_some_and(|c| c.is_whitespace()) {
        j += 1;
    }
    digit(folded, j)
}

/// The spaces and the hanging separator off both ends.
///
/// Whitespace of either width, and a `・` that had a label after it, or a
/// `▼` that had the episode after it (`灯台守の休日▼第27話`). A dash
/// is left where it is: the ones that turn up at the end of a cut name are
/// the closing half of a pair around a subtitle, and half a pair reads worse
/// than the whole of one.
fn tidy(name: &str) -> String {
    name.trim_matches(|c: char| fold(c).is_whitespace() || c == '・' || c == '▼')
        .to_string()
}

/// The character as it would be written in ASCII, for the shapes above to be
/// looked for once rather than once a width. One character for one, so that
/// what is found in the folded text is at the same place in the name.
fn fold(c: char) -> char {
    match c {
        '　' => ' ',
        '０'..='９' | 'Ａ'..='Ｚ' | 'ａ'..='ｚ' => char::from_u32(c as u32 - 0xFEE0)
            .unwrap_or(c)
            .to_ascii_lowercase(),
        '．' => '.',
        '＃' => '#',
        '（' => '(',
        '）' => ')',
        '［' => '[',
        '］' => ']',
        '＜' => '<',
        '＞' => '>',
        _ => c.to_ascii_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four ways a broadcast writes an episode number, and the marks and
    /// the block name around them.
    #[test]
    fn takes_the_episode_off() {
        assert_eq!(
            of("[字]アニメA・星降る夜の郵便局　＃03「初めての配達」"),
            "星降る夜の郵便局"
        );
        assert_eq!(of("＜アニメギルド＞灯台守の休日　#4"), "灯台守の休日");
        assert_eq!(of("アニメ　鉄塔のある街　第１０話"), "鉄塔のある街");
        assert_eq!(
            of("霧の中の図書館（３２）迷子の栞[解][字]"),
            "霧の中の図書館"
        );
        assert_eq!(of("風待ちの丘 ep．６「約束」"), "風待ちの丘");
        assert_eq!(
            of("四畳半ものがたり　42話「引っ越し」[字]"),
            "四畳半ものがたり"
        );
        assert_eq!(of("砂の音　最終話「さよなら」[終]"), "砂の音");
        assert_eq!(of("硝子の塔　ＥＰＩＳＯＤＥ　２４"), "硝子の塔");
        assert_eq!(of("灯台守の休日▼第２７話「再会」"), "灯台守の休日");
        // A mark between two words leaves one space, not two.
        assert_eq!(of("アニメ Paper Kites [Re] 風の街"), "Paper Kites 風の街");
        assert_eq!(of("Paper Kites　[新]　風の街"), "Paper Kites　風の街");
    }

    /// The season is the series' name and stays; the episode inside the
    /// season still goes.
    #[test]
    fn keeps_the_season() {
        assert_eq!(
            of("砂時計の向こう側 第2期　第27話「最後の一粒」"),
            "砂時計の向こう側 第2期"
        );
        assert_eq!(of("渡り鳥食堂 Season1#16-17"), "渡り鳥食堂 Season1");
        assert_eq!(
            of("やり直しの街(2nd season)#3-4"),
            "やり直しの街(2nd season)"
        );
    }

    /// A name with nothing in it to cut comes through as it is -- including
    /// the punctuation a rule that went looking for labels would eat.
    #[test]
    fn leaves_a_plain_name_alone() {
        assert_eq!(of("名もなき午後"), "名もなき午後");
        assert_eq!(of("硝子の塔-終幕-　第7幕"), "硝子の塔-終幕-");
        assert_eq!(of("アニメーションの作り方"), "アニメーションの作り方");
        assert_eq!(of("うたたねラジオ「ゲストは誰？」"), "うたたねラジオ");
        assert_eq!(of("「約束」"), "「約束」");
        // Brackets that are part of the title, between two letters, stay;
        // a mark in the same place, and a block's name before a space, go.
        assert_eq!(
            of("雨の日は【青い傘】で出かける　＃4"),
            "雨の日は【青い傘】で出かける"
        );
        assert_eq!(of("硝子の塔【終】第7幕"), "硝子の塔");
        assert_eq!(of("硝子の塔【特別編】　#2"), "硝子の塔");
        // A mark of three or more with the episode straight after it.
        assert_eq!(of("硝子の塔【最終回】第12話"), "硝子の塔");
        assert_eq!(of("硝子の塔【特別編】第3話"), "硝子の塔");
        assert_eq!(of("硝子の塔【字幕版】最終話"), "硝子の塔");
        assert_eq!(of("硝子の塔【完全版】前編"), "硝子の塔前編");
        assert_eq!(of("硝子の塔【完全版】１２"), "硝子の塔１２");
        assert_eq!(of("硝子の塔【終】#12"), "硝子の塔");
        // The episode inside it: the bracket goes, as it always did.
        assert_eq!(of("硝子の塔【第1話】決戦"), "硝子の塔決戦");
        assert_eq!(of("硝子の塔【EP.1】始まり"), "硝子の塔始まり");
        assert_eq!(of(""), "");
    }

    /// What a disc of them is called.
    #[test]
    fn shares_a_name() {
        let run = ["星降る夜の郵便局 #1 [字]", "星降る夜の郵便局 #2 [字]"];
        assert_eq!(shared(&run).as_deref(), Some("星降る夜の郵便局"));
        // One recording is a run of one.
        assert_eq!(
            shared(&["灯台守の休日　#4"]).as_deref(),
            Some("灯台守の休日")
        );
    }

    /// And when they do not agree, nothing -- so that the caller can say the
    /// one true thing about a mixture, which is when it was made. A season
    /// boundary is a disagreement like any other: the season is part of the
    /// name.
    #[test]
    fn says_nothing_for_a_mixture() {
        assert_eq!(shared(&["硝子の塔 #1", "名もなき午後"]), None);
        assert_eq!(
            shared(&["渡り鳥食堂 Season1#16", "渡り鳥食堂 Season2#3"]),
            None
        );
        assert_eq!(shared(&["風待ちの丘Ⅱ #1", "風待ちの丘Ⅲ #2"]), None);
        assert_eq!(shared::<&str>(&[]), None);
        assert_eq!(shared(&[""]), None);
        // A bare number is a title's own where it does not differ.
        assert_eq!(shared(&["硝子の塔 13 #1", "硝子の塔 13 #2"]).as_deref(), Some("硝子の塔 13"));
        assert_eq!(shared(&["硝子の塔 13", "名もなき午後 13"]), None);
    }

    /// A block and its series with nothing numbering it, beside a numbered
    /// one of the same: the numbered one says the bracket is the series'.
    /// On its own, or beside names that say nothing about it, it is read as
    /// a series and an episode's title, as before.
    #[test]
    fn a_block_and_its_series_beside_a_numbered_one() {
        let disc = ["日曜枠「灯台守の休日」　＃４３「霧の朝」[字]", "日曜枠「灯台守の休日」[字]"];
        assert_eq!(shared(&disc).as_deref(), Some("日曜枠「灯台守の休日」"));
        let disc = ["日曜枠「灯台守の休日」[字]", "日曜枠「灯台守の休日」 #44", "日曜枠「灯台守の休日」 #45"];
        assert_eq!(shared(&disc).as_deref(), Some("日曜枠「灯台守の休日」"));
        // Alone, or with only others like it: as `of` reads it.
        assert_eq!(shared(&["日曜枠「灯台守の休日」"]).as_deref(), Some("日曜枠"));
        assert_eq!(
            shared(&["灯台守の休日「霧の朝」", "灯台守の休日「凪の夜」"]).as_deref(),
            Some("灯台守の休日")
        );
        assert_eq!(
            shared(&["灯台守の休日「霧の朝」", "灯台守の休日 #3「凪の夜」"]).as_deref(),
            Some("灯台守の休日")
        );
        // Another series in the same block is still another series.
        assert_eq!(shared(&["日曜枠「灯台守の休日」 #43", "日曜枠「硝子の塔」"]), None);
        // And a name read the other way must match another name, not itself.
        assert_eq!(shared(&["日曜枠「灯台守の休日」", "日曜枠「硝子の塔」"]).as_deref(), Some("日曜枠"));
        // A bare number inside the block's brackets is not the episode's.
        assert_eq!(shared(&["日曜枠「硝子の塔 18 霧」 #44", "日曜枠「硝子の塔 18 霧」 2"]), None);
        assert_eq!(shared(&["日曜枠『硝子の塔 18 霧』 #44", "日曜枠『硝子の塔 18 霧』 2"]), None);
        assert_eq!(shared(&["（硝子の塔 18 霧） #44", "（硝子の塔 18 霧） 2"]), None);
    }

    /// The shapes a listing writes that the rules above did not cut: a
    /// channel's label after the name, an episode as a bare number or as a
    /// word and a number, and the season in either width.
    #[test]
    fn reads_the_other_shapes_of_a_series() {
        assert_eq!(of("灯台守の休日＜チャンネル初＞ #3-4"), "灯台守の休日");
        assert_eq!(of("＜チャンネル初＞"), "＜チャンネル初＞");
        assert_eq!(
            shared(&["風待ちの丘　１８　無罪の証明", "風待ちの丘　１９　帰郷"]).as_deref(),
            Some("風待ちの丘")
        );
        assert_eq!(
            shared(&["硝子の塔　request　19．", "硝子の塔　request　20．"]).as_deref(),
            Some("硝子の塔")
        );
        assert_eq!(
            shared(&["砂時計の向こう側 第3期 #1", "砂時計の向こう側 第３期 #2"]).as_deref(),
            Some("砂時計の向こう側 第3期")
        );
        // A single recording keeps its number: nothing says it is an episode.
        assert_eq!(shared(&["風待ちの丘　１８　無罪の証明"]).as_deref(), Some("風待ちの丘　１８　無罪の証明"));
    }

    /// What comes back is a series name, and read again it is the same one:
    /// every label off the end, and a block behind a hanging separator.
    #[test]
    fn a_series_name_read_again_is_itself() {
        assert_eq!(of("灯台守の休日＜チャンネル初＞＜字幕版＞ #3"), "灯台守の休日");
        assert_eq!(of("灯台守の休日 ＜チャンネル初＞・"), "灯台守の休日");
        assert_eq!(of("・＜アニメギルド＞灯台守の休日 #3"), "灯台守の休日");
        assert_eq!(of("[無][字]灯台守の休日 一挙放送 第13～24話"), "灯台守の休日 一挙放送");
        assert_eq!(of("灯台守の休日　１・２話"), "灯台守の休日");
        assert_eq!(of("[字]『灯台守の休日』第2期 全12話一挙放送"), "『灯台守の休日』第2期");
        assert_eq!(of("灯台守の休日 全１２話"), "灯台守の休日");
        // The bracket the episode stood in goes with it.
        assert_eq!(of("灯台守の休日（第3話）"), "灯台守の休日");
        assert_eq!(of("灯台守の休日「全12話一挙放送」"), "灯台守の休日");
        assert_eq!(of("（第3話）灯台守の休日"), "（第3話）灯台守の休日");
        // And one the series' name was in as well is closed again.
        assert_eq!(of("日曜枠「灯台守の休日　第1回　霧の朝」"), "日曜枠「灯台守の休日」");
        assert_eq!(of("灯台守の休日（Season2 #3）"), "灯台守の休日（Season2）");
        assert_eq!(of("日曜枠『灯台守「夏」第2話』"), "日曜枠『灯台守「夏」』");
        assert_eq!(of("灯台守の休日（再) #3"), "灯台守の休日（再)");
        // Whichever bracket it was, and a slip inside one left as it is.
        assert_eq!(of("灯台守の休日＜第3話＞"), "灯台守の休日");
        assert_eq!(of("灯台守の休日《第3話　霧の朝》"), "灯台守の休日");
        assert_eq!(of("灯台守の休日 [第3話　長い長い霧の朝]"), "灯台守の休日");
        assert_eq!(of("日曜枠《灯台守の休日　第1回　霧の朝》"), "日曜枠《灯台守の休日》");
        assert_eq!(of("『灯台守「夏』 #3"), "『灯台守「夏』");
        // The angle pair the other way round is the title's own.
        assert_eq!(of("灯台守の休日＞＜　第3話"), "灯台守の休日＞＜");
        assert_eq!(of("灯台守の休日＜新＞＜第3話＞"), "灯台守の休日");
        assert_eq!(of("灯台守＞休日＜第3話＞"), "灯台守＞休日");
        assert_eq!(of("日曜枠〔灯台守の休日　第1回〕"), "日曜枠〔灯台守の休日〕");
        assert_eq!(of("灯台“守“の休日　第1回"), "灯台“守“の休日");
        assert_eq!(of("日曜枠“灯台守の休日　第1回”"), "日曜枠“灯台守の休日”");
        assert_eq!(of("“灯台守の休日“　第1回"), "“灯台守の休日”");
        assert_eq!(of("“灯台守“の“休日　第1回“"), "“灯台守“の“休日”");
        assert_eq!(of("“灯台守の休日　第1回"), "“灯台守の休日”");
        // A pair inside the episode's own title, and a run with a tilde.
        assert_eq!(of("灯台守の休日「霧の「朝」」"), "灯台守の休日");
        assert_eq!(of("灯台守の休日「霧」「朝」"), "灯台守の休日「霧」");
        assert_eq!(of("灯台守の休日 第13~24話"), "灯台守の休日");
        // Two names that differ at a number inside the series' own bracket.
        assert_eq!(shared(&["枠《灯台 18 霧》", "枠《灯台 19 朝》"]), None);
        assert_eq!(of("灯台守の休日 第1～2期"), "灯台守の休日 第1～2期");
        assert_eq!(of("▼＜アニメギルド＞灯台守の休日"), "灯台守の休日");
        // Brackets in front of the number are the series', behind it the
        // episode's.
        assert_eq!(of("日曜枠「灯台守の休日」　＃４３「霧の朝」[字]"), "日曜枠「灯台守の休日」");
        assert_eq!(of("灯台守の休日「霧の朝」"), "灯台守の休日");
        for name in [
            "前編アニメSeason1【最終回】日【EP.1】＜ブロック＞＜ブロック＞",
            "期第)#>[字] ＜ブロック＞・",
            "・＜ブロック＞\u{3000}[終]最終」Season1",
            "epep第<第A>】>▼",
        ] {
            let once = of(name);
            assert_eq!(of(&once), once, "{name:?}");
        }
    }
}
