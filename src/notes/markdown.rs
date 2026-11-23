//! Markdown remains the source of truth. Editing styles retain every source
//! character, while the reading view uses the same tokens with markers hidden.
pub(crate) mod commands;
mod reading;

use std::ops::Range;
use eframe::egui::{self, Color32, FontId, Stroke, TextFormat, text::LayoutJob};
use crate::{model::Settings, theme};

pub(crate) use reading::render;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum List { Bullet, Number, Task, Quote }

impl List {
    fn prefix(self, number: usize) -> String {
        match self {
            Self::Bullet => "- ".into(),
            Self::Number => format!("{number}. "),
            Self::Task => "- [ ] ".into(),
            Self::Quote => "> ".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Block { Plain, Heading(u8), Item(List,bool), Rule, Table }
impl Block {
    pub(crate) fn list(self) -> Option<List> {
        match self { Self::Item(k,_) => Some(k), _ => None }
    }
}

pub(crate) struct Structure { pub indent: usize, pub prefix: usize, pub kind: Block }

pub(crate) fn classify(line: &str) -> Structure {
    let rest=line.trim_start_matches([' ', '\t']);
    let indent=line.len()-rest.len();
    let set=|prefix,kind| Structure{indent,prefix,kind};
    let trimmed=rest.trim_end();
    let bytes=rest.as_bytes();
    let count=bytes.iter().take_while(|b| **b==b'#').count();
    if indent<=3 && (1..=6).contains(&count) && (count==rest.len() || bytes[count].is_ascii_whitespace()) {
        return set(count+usize::from(bytes.get(count)==Some(&b' ')), Block::Heading(count as u8));
    }
    if trimmed.len()>=3 && matches!(bytes.first(), Some(b'-'|b'*'|b'_')) && trimmed.bytes().all(|b|b==bytes[0]) {
        return set(0,Block::Rule);
    }
    if let Some(tail)=rest.strip_prefix("> ") {return set(rest.len()-tail.len(),Block::Item(List::Quote,false));}
    if matches!(bytes.first(),Some(b'-'|b'+'|b'*')) && bytes.get(1)==Some(&b' ') {
        let tail=&rest[2..];
        if tail.starts_with("[ ] ") || tail.starts_with("[x] ") || tail.starts_with("[X] ") {
            return set(6,Block::Item(List::Task, !tail.starts_with("[ ]")));
        }
        return set(2,Block::Item(List::Bullet,false));
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits>0 && matches!(bytes.get(digits),Some(b'.'|b')')) && bytes.get(digits+1)==Some(&b' ') {
        return set(digits+2,Block::Item(List::Number,false));
    }
    set(0, if rest.starts_with('|') {Block::Table} else {Block::Plain})
}

#[derive(Clone,Copy,PartialEq,Eq)]
struct Fence(u8,usize);

fn fence_marker(line:&str)->Option<Fence>{
    let s=line.trim_start_matches(' ');
    if line.len()-s.len()>3{return None;}
    let first=*s.as_bytes().first()?;
    if !matches!(first,b'`'|b'~'){return None;}
    let n=s.bytes().take_while(|b| *b==first).count();
    if n<3 || (first==b'`' && s[n..].contains('`')) {return None;}
    Some(Fence(first,n))
}

fn fenced_line(line:&str, state:&mut Option<Fence>)->bool{
    let old=*state;
    if let Some(mark)=fence_marker(line) {
        match old {
            None => *state=Some(mark),
            Some(open) if mark.0==open.0 && mark.1>=open.1 && line.trim().len()==mark.1 => *state=None,
            _=>{}
        }
    }
    old.is_some() || state.is_some()
}

fn inside_code(prefix:&str)->bool{
    let mut state=None;
    for line in prefix.lines(){fenced_line(line,&mut state);}
    state.is_some()
}

pub(crate) fn outline(text:&str)->Vec<(u8,String,usize)> {
    let mut headings=Vec::new();
    let mut fence=None;
    let mut cursor=0;
    for line in text.split_inclusive('\n'){
        if !fenced_line(line,&mut fence){
            let b=classify(line);
            if let Block::Heading(n)=b.kind {
                let title=line[b.indent+b.prefix..].trim();
                let title=match title.trim_end_matches('#') {
                    s if s.ends_with(char::is_whitespace) => s.trim_end(),
                    _ => title,
                };
                headings.push((n,title.to_owned(),cursor));
            }
        }
        cursor+=line.chars().count();
    }
    headings
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Style {
    size:f32, text:Color32, weak:Color32, accent:Color32, link:Color32, code_bg:Color32, highlight:Color32, find:Color32,
}

impl Style {
    pub(crate) fn from_ui(ui:&egui::Ui, s:&Settings)->Self {
        let v=ui.visuals();
        let dark=v.dark_mode;
        Self { size:s.editor_font_size.clamp(9.0,48.0), text:v.text_color(),weak:v.weak_text_color(),
            accent:theme::accent(s), link:v.hyperlink_color, code_bg:v.code_bg_color,
            highlight:if dark{Color32::from_rgb(100,81,18)}else{Color32::from_rgb(255,229,132)},
            find:if dark{Color32::from_rgb(117,77,35)}else{Color32::from_rgb(255,202,127)} }
    }
}

#[derive(Clone,Copy,Default)]
struct Face { bold:bool, italic:bool, strike:bool, highlight:bool, code:bool }

#[derive(Clone,Copy,PartialEq,Eq)]
enum Ink<'a> { Body, Marker, Link(&'a str), Code }

#[derive(Clone,Copy)]
struct Span<'a> { text:&'a str, ink:Ink<'a>, face:Face }

#[derive(Clone,Copy)]
enum Piece<'a> { Text(Ink<'a>), Delimiter { index: usize, paired:bool } }
struct Token<'a> { text:&'a str, piece:Piece<'a> }

/// Avoid looking ahead to the same delimiter for each unmatched opening
/// bracket (a pasted page of '[' characters must stay cheap to lay out).
#[derive(Default)]
struct Lookahead { cached: Option<usize> }
impl Lookahead {
    fn next(&mut self, s:&str, start:usize, target:&str)->Option<usize>{
        if self.cached.is_none_or(|i|i<start) {
            self.cached=Some(s[start..].find(target).map_or(usize::MAX,|n|n+start));
        }
        self.cached.filter(|i|*i!=usize::MAX)
    }
}

fn inline<'a>(s:&'a str,mut emit:impl FnMut(Span<'a>)) {
    const MARKERS:[&str;9]=["***","___","**","__","*","_","~~","==","`"];
    let mut tokens=Vec::new();
    let mut openings=[None::<usize>;9];
    let mut bracket=Lookahead::default();
    let mut wikiclose=Lookahead::default();
    let mut paren=Lookahead::default();
    let mut codeclose=Lookahead::default();
    let mut angle=Lookahead::default();
    let mut pos=0;
    let mut plain=0;
    macro_rules! finish_plain { () => { if plain<pos { tokens.push(Token{text:&s[plain..pos],piece:Piece::Text(Ink::Body)}); } }; }
    macro_rules! push { ($slice:expr,$ink:expr) => { tokens.push(Token{text:$slice,piece:Piece::Text($ink)}) }; }
    while pos<s.len(){
        let tail=&s[pos..];
        let c=tail.chars().next().expect("nonempty suffix");
        if c=='\\' && tail.as_bytes().get(1).is_some_and(u8::is_ascii_punctuation) {
            finish_plain!(); push!(&s[pos..pos+1],Ink::Marker);push!(&s[pos+1..pos+2],Ink::Body);
            pos+=2; plain=pos;continue;
        }
        if c=='`' && let Some(end)=codeclose.next(s,pos+1,"`") {
            finish_plain!();push!(&s[pos..pos+1],Ink::Marker);push!(&s[pos+1..end],Ink::Code);push!(&s[end..end+1],Ink::Marker);
            pos=end+1;plain=pos;continue;
        }
        if tail.starts_with("[[") && let Some(end)=wikiclose.next(s,pos+2,"]]") {
            let target=&s[pos+2..end];
            finish_plain!();push!(&s[pos..pos+2],Ink::Marker);
            push!(target,Ink::Link(target));push!(&s[end..end+2],Ink::Marker);pos=end+2;plain=pos;continue;
        }
        let image=tail.starts_with("![");
        if (c=='[' || image) && let Some(middle)=bracket.next(s,pos+1+usize::from(image),"]")
            && s[middle+1..].starts_with('(') && let Some(end)=paren.next(s,middle+2,")")
        {
            let label_start=pos+1+usize::from(image);
            let link=&s[middle+2..end];
            finish_plain!();
            push!(&s[pos..label_start],Ink::Marker);
            push!(&s[label_start..middle],if image {Ink::Code} else {Ink::Link(link)});
            push!(&s[middle..end+1],Ink::Marker);
            pos=end+1;plain=pos;continue;
        }
        if c=='<' && let Some(end)=angle.next(s,pos+1,">") && commands::is_web_url(&s[pos+1..end]) {
            finish_plain!();push!(&s[pos..pos+1],Ink::Marker);push!(&s[pos+1..end],Ink::Link(&s[pos+1..end]));push!(&s[end..end+1],Ink::Marker);
            pos=end+1;plain=pos;continue;
        }
        if tail.starts_with("https://") || tail.starts_with("http://") {
            let link=tail.split(|c:char| c.is_whitespace() || matches!(c,'<'|'>'|']'|'\''|'"')).next().unwrap_or(tail)
                .trim_end_matches(['.',',',';',':','!',')']);
            finish_plain!();push!(link,Ink::Link(link));pos+=link.len();plain=pos;continue;
        }
        if matches!(c,'*'|'_'|'~'|'=') && let Some(n)=MARKERS.iter().position(|m|tail.starts_with(m)) {
            let mark=MARKERS[n]; let after=pos+mark.len();
            let prev=s[..pos].chars().next_back();
            let next=s[after..].chars().next();
            let intraword=c=='_' && prev.is_some_and(char::is_alphanumeric) && next.is_some_and(char::is_alphanumeric);
            if !intraword {
                finish_plain!();
                let mut paired=false;
                if openings[n].is_some() && prev.is_some_and(|x|!x.is_whitespace()){
                    let start=openings[n].take().expect("opening delimiter checked");
                    tokens[start].piece=Piece::Delimiter{index:n,paired:true};
                    paired=true;
                } else if next.is_some_and(|x|!x.is_whitespace()) {openings[n]=Some(tokens.len());}
                tokens.push(Token{text:mark,piece:Piece::Delimiter{index:n,paired}});
                pos=after;plain=pos;continue;
            }
        }
        pos+=c.len_utf8();
    }
    finish_plain!();
    let mut flags=[false;9];
    for t in tokens {
        let ink=match t.piece{
            Piece::Text(ink)=>ink,
            Piece::Delimiter{index,paired:true}=>{flags[index]=!flags[index];Ink::Marker},
            Piece::Delimiter{..}=>Ink::Body,
        };
        let face=Face{bold:flags[..4].iter().any(|x|*x),italic:flags[0]||flags[1]||flags[4]||flags[5],strike:flags[6],highlight:flags[7],code:ink==Ink::Code};
        emit(Span{text:t.text,ink,face});
    }
}

impl Style {
    fn format(&self,kind:Block,span:Span<'_>)->TextFormat {
        let heading=if let Block::Heading(n)=kind {n} else {0};
        let checked=matches!(kind,Block::Item(List::Task,true));
        let size=self.size * match heading{1=>1.9,2=>1.55,3=>1.3,4..=6=>1.1,_=>1.0};
        let color=match span.ink {
            Ink::Marker=>self.weak,
            Ink::Link(_)=>self.link,
            _ if checked || kind==Block::Rule=>self.weak,
            _=>self.text,
        };
        TextFormat{
            font_id: if span.face.code || kind==Block::Table{FontId::monospace(size)}else if heading>0 || span.face.bold {theme::bold(size)}else{FontId::proportional(size)},
            color,italics:span.face.italic || matches!(kind,Block::Item(List::Quote,_)),
            strikethrough: if checked || span.face.strike {Stroke::new(1.0,color)}else{Stroke::NONE},
            underline:if matches!(span.ink,Ink::Link(_)){Stroke::new(1.0,color)}else{Stroke::NONE},
            background:if span.face.code {self.code_bg}else if span.face.highlight {self.highlight}else{Color32::TRANSPARENT},
            ..Default::default()
        }
    }
}

fn plain_span<'a>(text:&'a str,ink:Ink<'_>)->Span<'a> { TextFormatInput {text,ink:match ink{Ink::Code=>Ink::Code,Ink::Marker=>Ink::Marker,_=>Ink::Body}, face:Face{code:ink==Ink::Code,..Default::default()}} }
type TextFormatInput<'a>=Span<'a>;

/// Case insensitive Unicode search. Match positions refer to original bytes,
/// even when lowercase expansion changes length (e.g. İ).
pub(crate) fn matches(text:&str,needle:&str)->Vec<Range<usize>>{
    if needle.is_empty() {return Vec::new();}
    if text.is_ascii() && needle.is_ascii(){
        return text.to_ascii_lowercase().match_indices(&needle.to_ascii_lowercase()).map(|(p,s)|p..p+s.len()).collect();
    }
    let mut folded=String::with_capacity(text.len());
    let mut boundaries=Vec::with_capacity(text.len().min(8192));
    for (source,c) in text.char_indices(){boundaries.push((folded.len(),source));folded.extend(c.to_lowercase());}
    boundaries.push((folded.len(),text.len()));
    let needle=needle.to_lowercase();
    folded.match_indices(&needle).filter_map(|(start,s)|{
        let a=boundaries.binary_search_by_key(&start,|p|p.0).ok()?;
        let b=boundaries.binary_search_by_key(&(start+s.len()),|p|p.0).ok()?;
        Some(boundaries[a].1..boundaries[b].1)
    }).collect()
}

pub(crate) fn highlight(text:&str,style:Style,found:&[Range<usize>])->LayoutJob{
    let mut job=LayoutJob::default();
    job.text.reserve(text.len());
    let mut match_index=0;
    let mut append=|span:Span<'_>,block:Block, accent:bool|{
        let base=job.text.len();
        let format=style.format(block,span);
        let mut start=base;
        let end=base+span.text.len();
        while start<end {
            while match_index<found.len() && found[match_index].end<=start {match_index+=1;}
            let hit=found.get(match_index);
            let in_match=hit.is_some_and(|r|r.start<=start && start<r.end);
            let next=hit.map_or(end,|r|end.min(if in_match {r.end}else{r.start}));
            let mut f=format.clone();
            if in_match {f.background=style.find;}
            if accent {f.color=style.accent;}
            job.append(&span.text[start-base..next-base],0.0,f);
            start=next;
        }
    };
    let mut fence=None;
    for line in text.split_inclusive('\n'){
        if fenced_line(line,&mut fence){
            append(plain_span(line,Ink::Code),Block::Plain,false);
            continue;
        }
        let b=classify(line.trim_end_matches(['\r','\n']));
        let prefix=b.indent+b.prefix;
        if prefix>0 {append(plain_span(&line[..prefix],Ink::Marker),b.kind,b.kind.list().is_some());}
        inline(&line[prefix..],|span|append(span,b.kind,false));
    }
    if text.is_empty(){job.append("",0.0,style.format(Block::Plain,plain_span("",Ink::Body)));}
    job
}

pub(crate) fn link_at(text:&str,cursor:usize)->Option<String>{
    let pos=commands::byte_at(text,cursor);
    let start=text[..pos].rfind('\n').map_or(0,|i|i+1);
    if inside_code(&text[..start]) {return None;}
    let line=text[start..].split('\n').next()?;
    let mut target=None;
    let mut at=start;
    inline(line,|s|{
        if (at..at+s.text.len()).contains(&pos) && let Ink::Link(url)=s.ink {target=Some(url.to_owned());}
        at+=s.text.len();
    });
    target
}
