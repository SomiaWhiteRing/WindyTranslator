//! Semantic grouping on *one source frame*. No file names, translated strings or
//! prior layout enter these decisions. Proposed groups own their constituent
//! source rows, rather than treating a display line break as an export boundary.

use std::collections::HashMap;

/// Lightweight geometry projection for semantic grouping. Rows must be sorted
/// by physical (top, left). Readings are literal source codepoints, never
/// normalised or reconstructed in the result.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextRow<'a> {
    pub left: i32,
    pub top: i32,
    pub text: &'a str,
}

pub(crate) const UNKNOWN: char = '\u{fffd}';
pub(crate) const INLINE: char = '\u{fffc}';

// Fold for delimiter *recognition only*, never for the serialized reading.
fn syntax(c: char) -> char {
    match c {
        '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        '｢' => '「',
        '｣' => '」',
        _ => c,
    }
}
fn n(text: &str) -> usize { text.chars().count() }
fn bullet(text: &str) -> bool { text.starts_with(['・', '･']) }
fn finish(text: &str) -> bool { text.ends_with(['。','！','？']) }
fn close_quote(text: &str) -> bool { text.ends_with(['」','』']) }
fn open_quote(text: &str) -> bool { text.starts_with(['「','『']) }
fn has_quote(text: &str) -> bool { text.contains(['「','」','『','』']) }
fn personal_slot(text: &str) -> bool {
    text.contains([':', '：', '→', '←', '↑', '↓', '◆', '★', '※', '【', '】', '［', '］', '[', ']'])
}
fn depth(text: &str, left: char, right: char) -> i32 {
    text.chars().map(syntax).map(|c| i32::from(c==left) - i32::from(c==right)).sum()
}
pub(super) fn balanced(text: &str, quotes: bool) -> bool {
    // Matching counts alone admit ")(...": require nesting as well. A
    // deliberately open quotation may join another measured line first.
    let mut stack = Vec::new();
    for c in text.chars().map(syntax) {
        match c {
            '('|'【'|'[' => stack.push(c),
            '「'|'『' if quotes => stack.push(c),
            ')'|'】'|']' => {
                if stack.pop() != Some(match c { ')' => '(', '】' => '【', _ => '[' }) { return false; }
            }
            '」'|'』' if quotes => {
                if stack.pop() != Some(if c=='」' {'「'} else {'『'}) { return false; }
            }
            _ => (),
        }
    }
    stack.is_empty()
}
fn suffix_parenthetical(text: &str) -> bool {
    let s: String = text.chars().map(syntax).collect();
    s.strip_suffix(')').and_then(|v| v.rsplit_once('('))
       .is_some_and(|(a,b)| !a.is_empty() && !b.is_empty() && !b.contains(['(',')']))
}
fn quote_ended_sentence(text: &str) -> bool {
    finish(text) || text.strip_suffix(['」','』']).is_some_and(finish)
}
fn prose(rows: &[TextRow<'_>], span: &[usize]) -> bool {
    if span.len()<2 { return false; }
    let texts=span.iter().map(|&i| rows[i].text).collect::<Vec<_>>();
    let first=texts[0]; let last=texts[texts.len()-1];
    let marks=texts.iter().filter(|s| bullet(s)).count();
    if marks==texts.len() { return false; }
    if marks==0 && texts.iter().all(|s| finish(s)) {
        let mut endings=HashMap::<String,usize>::new();
        for t in &texts {
            let ending=t.chars().rev().take(4).collect::<String>();
            if { let count=endings.entry(ending).or_default(); *count+=1; *count }*2 > texts.len(){ return false; }
        }
    }
    let normalized=first.chars().map(syntax).collect::<String>();
    if normalized.rsplit_once('(').is_some_and(|(_, rest)| !rest.contains(')'))
        && last.ends_with(['）',')']) { return true; }
    if open_quote(first) {
        return last.ends_with(['」','』','？','！','。','!','?']);
    }
    if texts.iter().any(|t| has_quote(t)) || texts.iter().filter(|t| suffix_parenthetical(t)).count()>=2 { return false; }
    texts[..texts.len()-1].iter().all(|s| n(s)>=4)
        && (n(last)>=4 || finish(last))
        && texts.iter().any(|s| n(s)>=7)
        && texts.iter().any(|s| s.contains(['，','。','！','？','、','；']))
        && (span.len()>=3 || !finish(first))
}
fn sentences(rows: &[TextRow<'_>], group: &[usize], out: &mut Vec<Vec<usize>>) {
    if group.len()<2 { return; }
    let first=rows[group[0]]; let last=rows[*group.last().unwrap()].text;
    if group.iter().any(|&i| rows[i].text.contains(UNKNOWN)) &&
       group[..group.len()-1].iter().any(|&i| finish(rows[i].text)) {
        // Never join *through* an unknown. Its acquired source boundary
        // remains Pending; do not fabricate a reading for its cell.
        for sub in group.split(|&i| rows[i].text.contains(UNKNOWN)) {
            sentences(rows, sub, out);
        }
        return;
    }
    let mut rest=group;
    if group.iter().any(|&i| has_quote(rows[i].text)) {
        if finish(last) && group.iter().all(|&i| (rows[i].left-first.left).abs()<=2) &&
           group[..group.len()-1].iter().all(|&i| n(rows[i].text)>=4 && !quote_ended_sentence(rows[i].text)) &&
           !group.iter().any(|&i| bullet(rows[i].text)) {
            out.push(group.to_vec()); return;
        }
        let mut start=0;
        for j in 1..group.len(){
            if close_quote(rows[group[j-1]].text) || open_quote(rows[group[j]].text) {
                if prose(rows, &group[start..j]) { out.push(group[start..j].to_vec()); }
                start=j;
            }
        }
        rest=&group[start..];
    }
    if !prose(rows,rest) { return; }
    if !rest.iter().any(|&i| rows[i].text.contains(['「','『','（','('])) {
        for i in 2..rest.len().saturating_sub(1) {
            if finish(rows[rest[i-1]].text) && prose(rows,&rest[..i]) && prose(rows,&rest[i..]){
                out.push(rest[..i].to_vec()); rest=&rest[i..]; break;
            }
        }
    }
    out.push(rest.to_vec());
}

/// Old paragraphs/_sentences/_prose semantics, including compact captions,
/// visible side-by-side choices and discontinuous row pitch. A returned group
/// is still only a proposal: erasure/surfaces/other owners are separate proof.
pub(super) fn paragraphs(rows: &[TextRow<'_>]) -> Vec<Vec<usize>> {
    let mut out=Vec::new();
    let mut group:Vec<usize>=Vec::new();
    let mut delimiter:Option<(char,char,i32)>=None;
    for (i,row) in rows.iter().enumerate(){
        let shared=(i>0 && rows[i-1].top==row.top) || rows.get(i+1).is_some_and(|r| r.top==row.top);
        if let Some((l,r,d))=delimiter {
            if !shared && i>0 && row.top-rows[i-1].top==16
              && (row.left-rows[group[0]].left).abs()<=12 && !row.text.starts_with(['・','●','◆','★','【']) {
                group.push(i); let d=d+depth(row.text,l,r);
                if d<=0 { out.push(std::mem::take(&mut group)); delimiter=None; }
                else { delimiter=Some((l,r,d)); }
                continue;
            }
            if group.len()>1 { out.push(std::mem::take(&mut group)); }
            group.clear(); delimiter=None;
        }
        if row.text.ends_with(['、','､','，']) {
            for (j,next) in rows.iter().enumerate().skip(i+1) {
                if next.top-row.top>=16{ break; }
                if next.top-row.top>=12 && (next.left-row.left).abs()<=1 { out.push(vec![i,j]); break; }
            }
        }
        if !shared {
            for (left,right) in [('(',')'),('【','】')] {
                let d=depth(row.text,left,right);
                let normalized=row.text.chars().map(syntax).collect::<String>();
                if d>0 && normalized.rsplit_once(left).is_some_and(|(_,t)|!t.contains(right)) {
                    sentences(rows,&group,&mut out);
                    group.clear();group.push(i); delimiter=Some((left,right,d)); break;
                }
            }
            if delimiter.is_some() { continue; }
        }
        let eligible=!shared && (open_quote(row.text) || !personal_slot(row.text));
        if let Some(last)=group.last() {
            let dx=row.left-rows[group[0]].left;
            if !eligible || row.top-rows[*last].top!=16 || !(-1..=12).contains(&dx)
                || (open_quote(row.text) && !row.text.contains(['」','』'])) {
                sentences(rows,&group,&mut out);group.clear();
            }
        }
        if eligible { group.push(i); }
    }
    sentences(rows,&group,&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn r(x:i32,y:i32,text:&str)->TextRow<'_>{TextRow{left:x,top:y,text}}
    #[test]
    fn source_paragraph_keeps_all_five_rows_but_stops_at_columns_and_gaps() {
        let text=["暗い夜が明けるまで","小道に並んだ灯を","ひとつずつ数えながら","その場所に向かって","二人は歩いていた。"];
        let rows:Vec<_>=text.iter().enumerate().map(|(j,t)| r(5,16*j as i32,t)).collect();
        assert_eq!(paragraphs(&rows), vec![vec![0,1,2,3,4]]);
        assert!(paragraphs(&[r(2,0,text[0]),r(130,0,"別の欄"),r(2,16,text[4])]).is_empty());
        assert!(paragraphs(&[r(2,0,text[0]),r(2,32,text[4])]).is_empty());
    }
    #[test]
    fn keeps_list_items_speakers_and_controls_independent() {
        let controls=[r(1,0,"・朝には進む。"),r(1,16,"・夜には進む。"),r(1,32,"・川辺を進む。")];
        assert!(paragraphs(&controls).is_empty());
        let speaker=[r(1,0,"「ここで待つ」"),r(1,16,"『どこへ行くの』")];
        assert!(paragraphs(&speaker).is_empty());
        assert!(paragraphs(&[r(1,0,"表示される値は"),r(1,16,"価格：百円")]).is_empty());
    }
    #[test]
    fn compact_continuation_only_joins_matching_column() {
        let rows=[r(4,20,"短い答え、"),r(48,26,"見出し"),r(5,33,"次の行")];
        assert_eq!(paragraphs(&rows),vec![vec![0,2]]);
    }
    #[test]
    fn fullwidth_delimiter_is_evidence_but_reading_is_unchanged() {
        let rows=[r(5,0,"注（青い"),r(7,16,"山の上）"),r(7,32,"別の項目")];
        assert_eq!(paragraphs(&rows),vec![vec![0,1]]);
        assert!(balanced(&format!("{}{}",rows[0].text,rows[1].text),true));
        assert!(!balanced("（］",true)); assert!(!balanced("）（",false));
        assert!(!balanced("「本文",true));
        assert_eq!(rows[0].text,"注（青い");
    }
}
