//! `organize`: make, rename, colour and remove what tasks and events are
//! kept in. A name that isn't there yet is made; everything else is for one
//! that is. For notes see `manage.rs`.
//!
//! What a call may do depends on what is there, so the permissions beyond
//! adding are checked here, for each item, and not in `access::check`.

use serde_json::Value;

use super::access::{self, Perm};
use super::tools::{self, clears, Args, Cx, Outcome};
use crate::quickadd::name_eq;
use crate::model::{self, At, Id, SortBy, LIST_COLORS};
use crate::views::tags::COLOR_NAMES;

pub(super) fn allow(cx: &Cx, perm: Perm) -> Result<(), String> {
    access::require(&cx.settings.mcp, perm).map_err(|r| r.message())
}

/// A colour by the name the app gives it, or as `#rrggbb`.
fn color(text: &str) -> Result<[u8; 3], String> {
    let text = text.trim();
    if let Some(i) = COLOR_NAMES.iter().position(|n| n.eq_ignore_ascii_case(text)) {
        return Ok(LIST_COLORS[i]);
    }
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6).and_then(|h| u32::from_str_radix(h, 16).ok());
    hex.map(|n| [(n >> 16) as u8, (n >> 8) as u8, n as u8])
        .ok_or_else(|| format!("Unknown color \u{201c}{text}\u{201d}; use #rrggbb or one of {}", COLOR_NAMES.join(", ").to_lowercase()))
}

/// The one of `all` with that name (compared as the other actions and quick
/// add do), or none; several are an error.
pub(super) fn named<'a>(all: impl Iterator<Item = (Id, &'a str)>, name: &str, what: &str) -> Result<Option<Id>, String> {
    let found: Vec<Id> = all.filter(|(_, n)| name_eq(n, name)).map(|(id, _)| id).collect();
    match found[..] {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        _ => Err(format!("There are several {what} called \u{201c}{}\u{201d}; the user has to rename one in Magnetite first (a list can be named Group/List)", name.trim())),
    }
}

fn new_name(a: &Args, field: &str) -> Result<Option<String>, String> {
    let Some(text) = a.str(field)? else { return Ok(None) };
    let name = model::clean_name(text, "");
    if name.is_empty() { Err(format!("{field} can't be empty")) } else { Ok(Some(name)) }
}

fn missing(what: &str, name: &str) -> String {
    format!("No {what} \u{201c}{}\u{201d}", name.trim())
}

/// Whether the call removes what it names, and nothing else.
fn removes(a: &Args) -> Result<bool, String> {
    let on = a.bool("remove")? == Some(true);
    let others = on && (a.str("rename")?.is_some() || a.str("color")?.is_some() || a.bool("visible")?.is_some() || a.str("sort")?.is_some() || a.names("order")?.is_some() || (a.str("list")?.is_some() && a.str("group")?.is_some()));
    if others { Err("remove goes alone with what is to be removed".into()) } else { Ok(on) }
}

/// The tags that a call which worked renamed (to what) or removed, for what
/// the window shows.
pub(super) fn tags_changed(args: &Value) -> Vec<(String, Option<String>)> {
    let calls = super::tools::items("tasks", args).ok().flatten().unwrap_or_else(|| vec![args.clone()]);
    let text = |call: &Value, field: &str| call.get(field).and_then(Value::as_str).and_then(model::clean_tag);
    calls.iter().filter_map(|call| {
        let (from, to) = (text(call, "tag")?, text(call, "rename"));
        (to.is_some() || call.get("remove") == Some(&Value::Bool(true))).then_some((from, to))
    }).collect()
}

pub fn tasks(cx: &mut Cx, a: &Args) -> Outcome {
    if a.str("sort")?.is_some() && a.str("list")?.is_none() {
        return Err("sort goes with list".into());
    }
    let mut given = Vec::new();
    for field in ["list", "group", "tag"] {
        if a.str(field)?.is_some() {
            given.push(field);
        }
    }
    removes(a)?;
    if a.names("order")?.is_some() {
        return in_order(cx, a);
    }
    if a.names("after")?.is_some() {
        return Err("after goes with order".into());
    }
    match given[..] {
        ["tag"] => tag(cx, a),
        ["group"] => group(cx, a),
        ["list"] | ["list", "group"] => list(cx, a),
        _ => Err("Name a list (with group for where it goes), a group of lists or a tag".into()),
    }
}

/// `now` with `first` moved to the start of it, or behind `after`, in the
/// order given.
fn arranged<T: PartialEq + Clone>(now: Vec<T>, first: Vec<T>, after: Option<T>) -> Result<Vec<T>, String> {
    if first.is_empty() {
        return Err("order can't be empty".into());
    }
    if first.iter().enumerate().any(|(i, x)| first[..i].contains(x)) || after.as_ref().is_some_and(|a| first.contains(a)) {
        return Err("order names something twice".into());
    }
    let mut seq: Vec<T> = now.into_iter().filter(|x| !first.contains(x)).collect();
    let at = after.map_or(0, |a| seq.iter().position(|x| *x == a).map_or(seq.len(), |i| i + 1));
    seq.splice(at..at, first);
    Ok(seq)
}

/// What `order` and `after` name, each looked up by `find`.
fn to_arrange<T>(a: &Args, mut find: impl FnMut(&str) -> Result<T, String>) -> Result<(Vec<T>, Option<T>), String> {
    let first = a.names("order")?.unwrap_or_default().iter().map(|n| find(n)).collect::<Result<_, _>>()?;
    let after = match a.names("after")?.as_deref() {
        None => None,
        Some([one]) => Some(find(one)?),
        Some(_) => return Err("after takes one name or id".into()),
    };
    Ok((first, after))
}

/// Put tasks of a list, its folders, lists, groups or tags in order: those
/// named come first (or behind `after`), the others follow as they were.
fn in_order(cx: &mut Cx, a: &Args) -> Outcome {
    for other in ["tag", "folder", "rename", "color"] {
        if a.str(other)?.is_some() {
            return Err(format!("order doesn't go with {other}"));
        }
    }
    allow(cx, Perm::TasksChange)?;
    let names = a.names("order")?.unwrap_or_default();
    if let Some(list) = a.str("list")? {
        if a.str("group")?.is_some() {
            return Err("order goes with a list (its tasks or folders) or a group (its lists), not both".into());
        }
        let place = tools::find_place(cx.store, a, None)?.ok_or("list can't be empty")?;
        if place.folder.is_some() {
            return Err("The tasks of a folder have the order of their list: give the list alone".into());
        }
        let l = cx.store.list(place.list).ok_or_else(|| missing("list", list))?;
        let (id, name) = (l.id, l.name.clone());
        let task = |n: &str| n.trim_start_matches('#').parse::<Id>().ok();
        if names.iter().all(|n| task(n).is_some()) {
            let (first, after) = to_arrange(a, |n| {
                let t = task(n).ok_or_else(|| format!("No task {n}"))?;
                match cx.store.task(t) {
                    Some(found) if found.list == id => Ok(t),
                    Some(_) => Err(format!("#{t} isn't in the list {name}")),
                    None => Err(tools::no_task(t)),
                }
            })?;
            let seq = arranged(cx.store.in_order(id), first, after)?;
            cx.store.set_order(&seq);
            let mut done = format!("Put {} of {name} in order", if names.len() == 1 { "a task".to_owned() } else { format!("{} tasks", names.len()) });
            done.push_str(&sorted(cx, a, id)?);
            return Ok(done);
        }
        if a.str("sort")?.is_some() {
            return Err("sort is for the tasks of a list; order had folders".into());
        }
        let l = cx.store.list(id).ok_or_else(|| missing("list", list))?;
        let find = |n: &str| {
            let (what, n) = (format!("folder in {name}, or task id,"), n.strip_prefix(&format!("{name}/")).unwrap_or(n));
            named(l.folders.iter().map(|f| (f.id, f.name.as_str())), n, "folders")?.ok_or_else(|| missing(&what, n))
        };
        let (first, after) = to_arrange(a, find)?;
        for f in arranged(l.folders.iter().map(|f| f.id).collect(), first, after)? {
            cx.store.place_task_folder(id, f, At::End);
        }
        return Ok(format!("Put the folders of {name} in order"));
    }
    if a.str("sort")?.is_some() {
        return Err("sort goes with list".into());
    }
    if names.iter().any(|n| n.starts_with('#')) {
        let tags = cx.store.tags_sorted();
        let (first, after) = to_arrange(a, |n| {
            let n = n.trim_start_matches('#');
            tags.iter().find(|t| model::tag_eq(t, n)).cloned().ok_or_else(|| missing("tag", n))
        })?;
        for t in arranged(tags.clone(), first, after)? {
            cx.store.place_tag(&t, At::End);
        }
        return Ok("Put the tags in order".into());
    }
    let groups = |cx: &Cx, n: &str| named(cx.store.folders.iter().map(|f| (f.id, f.name.as_str())), n, "groups");
    let into = match a.str("group")? {
        Some(g) if clears(g) => None,
        Some(g) => Some(groups(cx, g)?.ok_or_else(|| missing("group", g))?),
        None => {
            let (first, after) = to_arrange(a, |n| {
                groups(cx, n)?.ok_or_else(|| format!("{}. To order lists, give group too, \"\" for those in none; for tasks or folders, their list", missing("group", n)))
            })?;
            for f in arranged(cx.store.folders_sorted().iter().map(|f| f.id).collect(), first, after)? {
                cx.store.place_folder(f, At::End);
            }
            return Ok("Put the groups in order".into());
        }
    };
    let place = into.and_then(|g| cx.store.folder(g)).map_or_else(|| "outside groups".to_owned(), |f| format!("in {}", f.name));
    let here: Vec<(Id, String)> = cx.store.lists_in(into).iter().map(|l| (l.id, l.name.clone())).collect();
    let find = |n: &str| named(here.iter().map(|(id, n)| (*id, n.as_str())), n, "lists")?.ok_or_else(|| missing(&format!("list {place} called"), n));
    let (first, after) = to_arrange(a, find)?;
    for l in arranged(here.iter().map(|(id, _)| *id).collect(), first, after)? {
        cx.store.place_list(l, into, At::End);
    }
    Ok(format!("Put the lists {place} in order"))
}

/// Set how the list sorts its tasks, if `sort` says so, and what to know
/// about an order it doesn't show.
fn sorted(cx: &mut Cx, a: &Args, list: Id) -> Result<String, String> {
    let sort = a.str("sort")?.map(tools::sort_by).transpose()?;
    let everywhere = cx.settings.sort;
    let Some(l) = cx.store.list(list) else { return Ok(String::new()) };
    if let Some(sort) = sort {
        if l.own.sort != sort {
            if let Some(l) = cx.store.list_mut(list) {
                l.own.sort = sort;
            }
        }
        let name = |s: SortBy| s.label().to_lowercase();
        return Ok(sort.map_or_else(|| format!("; it is sorted by {} again, as everywhere", name(everywhere)), |s| format!("; it is sorted by {}", name(s))));
    }
    Ok(match l.own.sort.unwrap_or(everywhere) {
        SortBy::Manual => String::new(),
        s => format!(". The user sees it sorted by {}; sort=manual shows this order", s.label().to_lowercase()),
    })
}

fn tag(cx: &mut Cx, a: &Args) -> Outcome {
    let name = model::clean_tag(a.need_str("tag")?).ok_or("tag can't be empty")?;
    let there = cx.store.all_tags().into_iter().find(|t| model::tag_eq(t, &name));
    let Some(mut name) = there else { return Err(format!("{}. A tag is made by giving it to a task", missing("tag", &name))) };
    if a.str("folder")?.is_some() {
        return Err("folder goes with list".into());
    }
    if removes(a)? {
        allow(cx, Perm::TasksDelete)?;
        let n = cx.store.delete_tag(&name);
        return Ok(format!("Removed the tag {name} from {n} tasks"));
    }
    allow(cx, Perm::TasksChange)?;
    let (rename, paint) = (a.str("rename")?, a.str("color")?);
    if rename.is_none() && paint.is_none() {
        return Err("Say rename, color or remove".into());
    }
    let paint = paint.map(|c| if clears(c) { Ok(None) } else { color(c).map(Some) }).transpose()?;
    let (was, mut joined) = (name.clone(), false);
    if let Some(to) = rename {
        let to = model::clean_tag(to).ok_or("rename can't be empty")?;
        joined = !model::tag_eq(&was, &to) && cx.store.all_tags().iter().any(|t| model::tag_eq(t, &to));
        name = cx.store.rename_tag(&was, &to).unwrap_or(name);
    }
    if let Some(c) = paint {
        cx.store.set_tag_color(&name, c);
    }
    Ok(match (was == name, joined) {
        (true, _) => format!("Changed the tag {name}"),
        (_, true) => format!("Joined the tag {was} to {name}"),
        _ => format!("Renamed the tag {was} to {name}"),
    })
}

fn group(cx: &mut Cx, a: &Args) -> Outcome {
    let mut name = new_name(a, "group")?.ok_or("group is required")?;
    if a.str("color")?.is_some() || a.str("folder")?.is_some() {
        return Err("A group takes rename or remove".into());
    }
    let found = named(cx.store.folders.iter().map(|f| (f.id, f.name.as_str())), &name, "groups")?;
    if let Some(f) = found.and_then(|id| cx.store.folder(id)) {
        name.clone_from(&f.name);
    }
    let (remove, rename) = (removes(a)?, new_name(a, "rename")?);
    match (found, remove, rename) {
        (None, false, None) => {
            cx.store.add_folder(&name);
            Ok(format!("Made the group {name}"))
        }
        (None, ..) => Err(missing("group", &name)),
        (Some(id), true, _) => {
            allow(cx, Perm::TasksDelete)?;
            cx.store.delete_folder(id);
            Ok(format!("Removed the group {name}; its lists stay"))
        }
        (Some(id), _, Some(to)) => {
            allow(cx, Perm::TasksChange)?;
            if named(cx.store.folders.iter().filter(|f| f.id != id).map(|f| (f.id, f.name.as_str())), &to, "groups")?.is_some() {
                return Err(format!("There is a group {to} already"));
            }
            if let Some(f) = cx.store.folder_mut(id) {
                f.name.clone_from(&to);
            }
            Ok(format!("Renamed the group {name} to {to}"))
        }
        (Some(_), ..) => Ok(format!("The group {name} is there already")),
    }
}

/// Put the list in that group of the sidebar, made if it isn't there, or in none.
fn put_in(cx: &mut Cx, list: Id, name: &str, group: &str) -> Outcome {
    let into = if clears(group) {
        None
    } else {
        let there = named(cx.store.folders.iter().map(|f| (f.id, f.name.as_str())), group, "groups")?;
        Some(there.unwrap_or_else(|| cx.store.add_folder(group)))
    };
    if cx.store.list(list).is_some_and(|l| l.folder != into) {
        cx.store.place_list(list, into, At::End);
    }
    Ok(if into.is_none() { format!("Took {name} out of its group") } else { format!("Put {name} in the group {}", group.trim()) })
}

fn list(cx: &mut Cx, a: &Args) -> Outcome {
    let mut name = new_name(a, "list")?.ok_or("list is required")?;
    // An empty one must never leave the whole list to be removed.
    let mut folder = new_name(a, "folder")?;
    let by_name = |cx: &Cx, name: &str| named(cx.store.lists.iter().map(|l| (l.id, l.name.as_str())), name, "lists");
    let mut found = by_name(cx, &name)?;
    // "List/Folder", as elsewhere.
    let mut group = a.str("group")?.map(str::to_owned);
    if let (None, Some((l, f))) = (found, name.split_once('/')) {
        let (l, f) = (l.trim().to_owned(), f.trim().to_owned());
        if l.is_empty() || f.is_empty() {
            return Err("list must be a name, or List/Folder".into());
        }
        // "Group/List" is how `lists` writes a list that is in a group; its
        // folder can follow.
        let into = named(cx.store.folders.iter().map(|f| (f.id, f.name.as_str())), &l, "groups")?;
        let in_group = |cx: &Cx, name: &str| named(cx.store.lists.iter().filter(|x| into.is_some() && x.folder == into).map(|x| (x.id, x.name.as_str())), name, "lists");
        let (grouped, plain) = (in_group(cx, &f)?, by_name(cx, &l)?);
        match (grouped, f.split_once('/')) {
            (Some(id), _) => (found, name) = (Some(id), f),
            (None, Some((list, inner))) if folder.is_none() && (plain.is_none() || in_group(cx, list)?.is_some()) => {
                let (list, inner) = (list.trim().to_owned(), inner.trim().to_owned());
                if list.is_empty() || inner.is_empty() || inner.contains('/') {
                    return Err("list must be a name, List/Folder, or Group/List/Folder".into());
                }
                found = in_group(cx, &list)?;
                (name, folder) = (list, Some(inner));
                if found.is_none() {
                    group.get_or_insert(l);
                }
            }
            // A list of that name elsewhere is another one: this makes one here.
            (None, None) if plain.is_none() && into.is_some() => {
                group.get_or_insert(l);
                name = f;
            }
            _ if folder.is_some() || f.contains('/') => return Err(missing("list", &name)),
            _ => (found, name, folder) = (plain, l, Some(f)),
        }
    }
    if let Some(l) = found.and_then(|id| cx.store.list(id)) {
        name.clone_from(&l.name); // As it is written there.
    }
    let remove = removes(a)?;
    let rename = new_name(a, "rename")?;
    let paint = a.str("color")?.map(color).transpose()?;
    if found.is_none() && (remove || rename.is_some()) {
        return Err(missing("list", &name));
    }
    let mut done = Vec::new();
    let made = found.is_none();
    let id = found.unwrap_or_else(|| cx.store.add_list(&name, None));
    if made {
        done.push(format!("Made the list {name}"));
    }
    let given_group = a.str("group")?.is_some();
    let Some(folder) = folder else {
        if remove {
            allow(cx, Perm::TasksDelete)?;
            if cx.store.lists.len() <= 1 {
                return Err("The last list can't be removed".into());
            }
            let n = cx.store.delete_list(id);
            return Ok(format!("Deleted the list {name} with {n} tasks; it is in the trash"));
        }
        let sort = a.str("sort")?.is_some();
        if !made && (rename.is_some() || paint.is_some() || group.is_some() || sort) {
            allow(cx, Perm::TasksChange)?;
        }
        if let Some(to) = rename {
            if by_name(cx, &to)?.is_some_and(|other| other != id) {
                return Err(format!("There is a list {to} already"));
            }
            if let Some(l) = cx.store.list_mut(id) {
                l.name.clone_from(&to);
            }
            done.push(format!("Renamed the list {name} to {to}"));
        }
        if let Some(c) = paint {
            if let Some(l) = cx.store.list_mut(id) {
                l.color = c;
            }
            if !made {
                done.push(format!("Changed the color of {name}"));
            }
        }
        if let Some(group) = group {
            done.push(put_in(cx, id, &name, &group)?);
        }
        if sort {
            let how = sorted(cx, a, id)?;
            done.push(format!("Changed how {name} is sorted{}", how.replacen("; it is", ": it is", 1)));
        }
        return Ok(if done.is_empty() { format!("The list {name} is there already") } else { done.join("; ") });
    };
    if a.str("sort")?.is_some() {
        return Err("sort is for a whole list".into());
    }
    if paint.is_some() || given_group {
        return Err("A folder of a list has no color or group; name the list alone for those".into());
    }
    if let Some(group) = group {
        done.push(put_in(cx, id, &name, &group)?); // A list made just now.
    }
    let of = |cx: &Cx, name: &str| named(cx.store.list(id).into_iter().flat_map(|l| &l.folders).map(|f| (f.id, f.name.as_str())), name, "folders");
    let there = of(cx, &folder)?;
    let folder = there.and_then(|f| cx.store.task_folder(id, f)).map_or(folder, |f| f.name.clone());
    match (there, remove, rename) {
        (None, false, None) => {
            cx.store.add_task_folder(id, &folder);
            done.push(format!("Made the folder {name}/{folder}"));
        }
        (None, ..) => return Err(missing("folder", &format!("{name}/{folder}"))),
        (Some(f), true, _) => {
            allow(cx, Perm::TasksDelete)?;
            cx.store.delete_task_folder(id, f);
            done.push(format!("Removed the folder {name}/{folder}; its tasks stay in {name}"));
        }
        (Some(f), _, Some(to)) => {
            allow(cx, Perm::TasksChange)?;
            if of(cx, &to)?.is_some_and(|other| other != f) {
                return Err(format!("There is a folder {name}/{to} already"));
            }
            cx.store.rename_task_folder(id, f, &to);
            done.push(format!("Renamed the folder {name}/{folder} to {to}"));
        }
        (Some(_), ..) => done.push(format!("The folder {name}/{folder} is there already")),
    }
    Ok(done.join("; "))
}

pub fn calendar(cx: &mut Cx, a: &Args) -> Outcome {
    if a.names("order")?.is_some() {
        if a.str("calendar")?.is_some() || a.str("rename")?.is_some() || a.str("color")?.is_some() || a.bool("visible")?.is_some() || removes(a)? {
            return Err("order goes alone, with after".into());
        }
        allow(cx, Perm::CalendarChange)?;
        let find = |n: &str| named(cx.events.calendars.iter().map(|c| (c.id, c.name.as_str())), n, "calendars")?.ok_or_else(|| missing("calendar", n));
        let (first, after) = to_arrange(a, find)?;
        // Subscribed ones come after the user's own, whatever is asked.
        let seq = arranged(cx.events.calendars_sorted().iter().map(|c| c.id).collect(), first, after)?;
        for c in seq {
            cx.events.place_calendar(c, At::End);
        }
        return Ok("Put the calendars in order (subscribed ones stay after the user's own)".into());
    }
    if a.names("after")?.is_some() {
        return Err("after goes with order".into());
    }
    let mut name = new_name(a, "calendar")?.ok_or("calendar is required")?;
    let by_name = |cx: &Cx, name: &str| named(cx.events.calendars.iter().map(|c| (c.id, c.name.as_str())), name, "calendars");
    let found = by_name(cx, &name)?;
    if let Some(c) = found.and_then(|id| cx.events.calendar(id)) {
        name.clone_from(&c.name);
    }
    let (remove, rename) = (removes(a)?, new_name(a, "rename")?);
    let (paint, shown) = (a.str("color")?.map(color).transpose()?, a.bool("visible")?);
    let Some(id) = found else {
        if remove || rename.is_some() {
            return Err(missing("calendar", &name));
        }
        let next = LIST_COLORS[cx.events.calendars.len() % LIST_COLORS.len()];
        let id = cx.events.add_calendar(&name, paint.unwrap_or(next));
        if let (Some(shown), Some(c)) = (shown, cx.events.calendar_mut(id)) {
            c.visible = shown;
        }
        return Ok(format!("Made the calendar {name}"));
    };
    if remove {
        allow(cx, Perm::CalendarDelete)?;
        if cx.events.is_read_only(id) {
            return Err(format!("{name} is a subscribed calendar, which wouldn't go to the trash; the user can unsubscribe in Magnetite"));
        }
        let n = cx.events.delete_calendar(id).ok_or("The last calendar can't be removed")?;
        return Ok(format!("Deleted the calendar {name} with {n} events; it is in the trash"));
    }
    if rename.is_none() && paint.is_none() && shown.is_none() {
        return Ok(format!("The calendar {name} is there already"));
    }
    allow(cx, Perm::CalendarChange)?;
    if let Some(to) = &rename {
        if by_name(cx, to)?.is_some_and(|other| other != id) {
            return Err(format!("There is a calendar {to} already"));
        }
    }
    if let Some(c) = cx.events.calendar_mut(id) {
        c.color = paint.unwrap_or(c.color);
        c.visible = shown.unwrap_or(c.visible);
        if let Some(to) = &rename {
            c.name.clone_from(to);
        }
    }
    Ok(match rename {
        Some(to) => format!("Renamed the calendar {name} to {to}"),
        None => format!("Changed the calendar {name}"),
    })
}

#[cfg(test)]
mod tests {
    use super::super::bridge::{run, run_in_app};
    use super::super::help;
    use super::*;
    use crate::state::{AppState, Selection};
    use crate::storage::Storage;
    use serde_json::json;
    use std::path::PathBuf;

    struct World(AppState, PathBuf);

    impl World {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("magnetite-organize-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let mut st = AppState::new(Storage::new(root.clone()));
            st.settings.mcp = access::everything();
            Self(st, root)
        }

        fn call(&mut self, tool: &str, mut args: Value) -> Outcome {
            args["action"] = "organize".into();
            run_in_app(&mut self.0, tool, &args)
        }

        fn ok(&mut self, tool: &str, args: Value) -> String {
            self.call(tool, args.clone()).unwrap_or_else(|e| panic!("{args}: {e}"))
        }

        fn list(&self, name: &str) -> &model::List {
            self.0.store.lists.iter().find(|l| l.name == name).unwrap_or_else(|| panic!("no list {name}"))
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    #[test]
    fn lists_and_groups_are_made_changed_and_removed() {
        let mut w = World::new("lists");
        let e = w.call("tasks", json!({"group": "Uni", "items": ["Physics", {"list": "Physics/Labs"}]})).unwrap_err();
        assert!(e.starts_with("Item 2: A folder of a list has no color or group"), "{e}");
        let said = w.ok("tasks", json!({"group": "Uni", "items": ["Physics", {"list": "History", "color": "Red"}]}));
        assert_eq!(said, "Organized 2 things:\nMade the list Physics; Put Physics in the group Uni\nMade the list History; Put History in the group Uni");
        let uni = w.0.store.folders[0].id;
        assert_eq!((w.list("Physics").folder, w.list("History").folder, w.list("History").color), (Some(uni), Some(uni), LIST_COLORS[2]));
        // By the name `lists` shows it with; a new one goes in that group.
        assert_eq!(w.ok("tasks", json!({"list": "Uni/physics"})), "The list Physics is there already");
        w.ok("tasks", json!({"list": "Uni/Physics", "folder": "Labs"}));
        assert_eq!(w.list("Physics").folders.len(), 1);
        w.ok("tasks", json!({"list": "Uni/Art"}));
        assert_eq!(w.list("Art").folder, Some(uni));
        // As far down as a folder, the list made or not.
        w.ok("tasks", json!({"list": "uni/physics/Problems"}));
        assert_eq!(w.list("Physics").folders.len(), 2);
        assert_eq!(w.ok("tasks", json!({"list": "Uni/Math/Sheets"})), "Made the list Math; Put Math in the group Uni; Made the folder Math/Sheets");
        assert_eq!((w.list("Math").folder, w.list("Math").folders.len()), (Some(uni), 1));
        assert!(w.call("tasks", json!({"list": "Physics/Labs/More"})).is_err());
        // A list called as the group is, and names as quick add reads them.
        w.0.store.add_list("Uni", None);
        w.ok("tasks", json!({"list": "Uni/Math/Exams"}));
        assert_eq!(w.list("Math").folders.len(), 2);
        assert_eq!(w.ok("tasks", json!({"list": "Uni/Math", "folder": "exams"})), "The folder Math/Exams is there already");
        w.ok("tasks", json!({"list": "Home work"}));
        assert_eq!(w.ok("tasks", json!({"list": "home-work"})), "The list Home work is there already");
        w.ok("tasks", json!({"list": "Physics", "rename": "Mechanics", "group": ""}));
        assert_eq!(w.list("Mechanics").folder, None);
        assert!(w.call("tasks", json!({"list": "Mechanics", "rename": "history"})).is_err());
        w.ok("tasks", json!({"list": "Mechanics/labs", "rename": "Lab work"}));
        assert_eq!(w.list("Mechanics").folders[0].name, "Lab work");
        w.ok("tasks", json!({"group": "Empty"}));
        w.ok("tasks", json!({"group": "Uni", "rename": "College"}));
        let lists = run_in_app(&mut w.0, "tasks", &json!({"action": "lists"})).unwrap();
        assert!(lists.contains("College/History: 0 open") && lists.contains("Empty groups: Empty"), "{lists}");
        assert_eq!(w.ok("tasks", json!({"group": "College", "remove": true})), "Removed the group College; its lists stay");
        assert_eq!(w.list("History").folder, None);
    }

    #[test]
    fn a_folder_field_never_widens_what_is_removed() {
        let mut w = World::new("wide");
        w.ok("tasks", json!({"list": "School/Homework"}));
        for args in [
            json!({"list": "School", "folder": "", "remove": true}),
            json!({"list": "School", "folder": "Nope", "remove": true}),
            json!({"list": "School/Nope", "remove": true}),
            json!({"list": "School", "remove": true, "rename": "x"}),
            json!({"list": "School", "group": "Uni", "remove": true}),
            json!({"list": "School", "tag": "x", "remove": true}),
            json!({"remove": true}),
        ] {
            assert!(w.call("tasks", args.clone()).is_err(), "{args}");
        }
        assert_eq!(w.list("School").folders.len(), 1);
    }

    #[test]
    fn a_removed_list_comes_back_with_undo_and_the_last_one_stays() {
        let mut w = World::new("undo");
        w.ok("tasks", json!({"list": "School/Homework"}));
        let id = w.list("School").id;
        run_in_app(&mut w.0, "tasks", &json!({"action": "add", "title": "Essay", "list": "School/Homework"})).unwrap();
        w.0.selection = Selection::List(id);
        assert_eq!(w.ok("tasks", json!({"list": "school", "remove": true})), "Deleted the list School with 1 tasks; it is in the trash");
        assert!(w.0.store.list(id).is_none() && w.0.selection != Selection::List(id));
        let toast = w.0.toasts.pop().unwrap();
        crate::trash::undo(&mut w.0, &toast.undo);
        assert_eq!(w.0.store.tasks.iter().filter(|t| t.title == "Essay").count(), 1);
        // Its tasks stay when only the folder goes.
        w.ok("tasks", json!({"list": "School/Homework", "remove": true}));
        assert!(w.0.store.tasks.iter().any(|t| t.title == "Essay" && t.folder.is_none()));
        let names: Vec<String> = w.0.store.lists.iter().map(|l| l.name.clone()).collect();
        let e = w.call("tasks", json!({"remove": true, "items": names})).unwrap_err();
        assert!(e.contains("last list") && e.contains("Nothing was changed"), "{e}");
        assert_eq!(w.0.store.lists.len(), names.len());
    }

    #[test]
    fn a_tag_that_changes_changes_in_what_is_shown() {
        let mut w = World::new("tags");
        run_in_app(&mut w.0, "tasks", &json!({"action": "add", "items": [{"title": "a", "tags": ["2026", "old"]}, {"title": "b", "tags": ["new"]}]})).unwrap();
        w.0.selection = Selection::Tag("old".into());
        w.0.filter.toggle_tag("2026");
        w.0.open_pane(crate::state::Section::Tasks);
        w.0.in_other(|st| st.selection = Selection::Tag("old".into())).unwrap();
        assert_eq!(w.ok("tasks", json!({"tag": "#old", "rename": "new", "color": "teal"})), "Joined the tag old to new");
        assert_eq!(w.0.selection, Selection::Tag("new".into()));
        assert_eq!(w.0.in_other(|st| st.selection.clone()), Some(Selection::Tag("new".into())));
        assert_eq!(w.0.store.tag_color("new"), LIST_COLORS[5]);
        assert_eq!(w.ok("tasks", json!({"tag": "2026", "remove": true})), "Removed the tag 2026 from 1 tasks");
        assert!(w.0.toasts.iter().any(|t| t.text == "Assistant: Removed the tag 2026 from 1 tasks"));
        assert!(!w.0.filter.has_tag("2026"));
        assert!(w.call("tasks", json!({"tag": "nope", "color": "red"})).unwrap_err().contains("giving it to a task"));
    }

    #[test]
    fn calendars_are_made_changed_and_removed() {
        let mut w = World::new("calendars");
        w.ok("calendar", json!({"items": ["School", {"calendar": "Club", "color": "#010203", "visible": false}]}));
        let find = |w: &World, n: &str| w.0.events.calendars.iter().find(|c| c.name == n).cloned();
        let club = find(&w, "Club").unwrap();
        assert_eq!((club.color, club.visible), ([1, 2, 3], false));
        assert!(help_text(&mut w).contains("Club (hidden)"));
        w.ok("calendar", json!({"calendar": "club", "rename": "Chess", "visible": true}));
        assert!(w.call("calendar", json!({"calendar": "Chess", "rename": "school"})).is_err());
        assert_eq!(find(&w, "Chess").map(|c| (c.id, c.visible)), Some((club.id, true)));
        w.ok("calendar", json!({"calendar": "Chess", "remove": true}));
        assert!(find(&w, "Chess").is_none() && w.0.toasts.last().unwrap().undo.len() == 1);
        assert!(w.call("calendar", json!({"calendar": "Chess", "color": "blurple"})).unwrap_err().contains("#rrggbb"));
    }

    fn help_text(w: &mut World) -> String {
        run_in_app(&mut w.0, "calendar", &json!({"action": "help"})).unwrap()
    }

    #[test]
    fn folders_are_made_and_notes_pinned_and_starred_open_or_closed() {
        let mut w = World::new("notes");
        w.0.notes.create_file("School", "Essay", "md", "x\n").unwrap();
        assert_eq!(w.ok("notes", json!({"path": "school/Physics/Labs/", "kind": "notebook"})), "Made the folder School/Physics/Labs/");
        assert!(w.0.notes.entries.iter().any(|e| e.rel == "School/Physics/Labs" && e.is_notebook()));
        w.ok("notes", json!({"path": "School/", "kind": "folder"}));
        assert!(w.0.notes.entries.iter().any(|e| e.rel == "School" && !e.is_notebook()));
        assert_eq!(w.ok("notes", json!({"path": "Essay", "pin": true, "star": true})), "School/Essay.md is now pinned and starred");
        for bad in [json!({"path": "School/", "pin": true}), json!({"path": "Essay", "kind": "folder"}), json!({"path": "Essay"}), json!({"path": "Nope", "pin": true}), json!({"path": "New/", "star": true})] {
            assert!(w.call("notes", bad.clone()).is_err(), "{bad}");
        }
        assert!(!w.1.join("Notes database/New").exists());
        w.0.storage.save_settings(&w.0.settings).unwrap();
        // The same without the window.
        run(&w.1, "notes", &json!({"action": "organize", "path": "Essay", "pin": false})).unwrap();
        run(&w.1, "notes", &json!({"action": "organize", "path": "Club/"})).unwrap();
        run(&w.1, "tasks", &json!({"action": "organize", "list": "Shopping"})).unwrap();
        let st = AppState::new(Storage::new(w.1.clone()));
        assert!(st.notes.marks.is_starred("School/Essay.md") && !st.notes.marks.is_pinned("School/Essay.md"));
        assert!(st.notes.entries.iter().any(|e| e.rel == "Club" && e.is_dir));
        assert!(st.store.lists.iter().any(|l| l.name == "Shopping"));
        let marks = st.storage.note_marks_path();
        std::fs::write(&marks, "{not json").unwrap();
        run(&w.1, "notes", &json!({"action": "organize", "path": "Essay", "pin": true})).unwrap_err();
        assert_eq!(std::fs::read_to_string(&marks).unwrap(), "{not json");
    }

    #[test]
    fn what_is_there_already_needs_the_permission_to_change_or_delete_it() {
        let mut w = World::new("perms");
        w.ok("tasks", json!({"list": "School/Homework"}));
        w.ok("tasks", json!({"group": "Uni"}));
        w.ok("calendar", json!({"calendar": "Club"}));
        w.0.notes.create_file("School", "Essay", "md", "x\n").unwrap();
        run_in_app(&mut w.0, "tasks", &json!({"action": "add", "title": "a", "tags": ["t"]})).unwrap();
        let mcp = &mut w.0.settings.mcp;
        (mcp.tasks_change, mcp.calendar_change, mcp.notes_change) = (false, false, false);
        (mcp.tasks_delete, mcp.calendar_delete) = (false, false);
        for (tool, args) in [
            ("tasks", json!({"list": "School", "rename": "x"})),
            ("tasks", json!({"list": "School", "color": "blue"})),
            ("tasks", json!({"list": "School", "group": "Uni"})),
            ("tasks", json!({"list": "School", "remove": true})),
            ("tasks", json!({"list": "School/Homework", "rename": "x"})),
            ("tasks", json!({"list": "School/Homework", "remove": true})),
            ("tasks", json!({"group": "Uni", "rename": "x"})),
            ("tasks", json!({"group": "Uni", "remove": true})),
            ("tasks", json!({"tag": "t", "rename": "x"})),
            ("tasks", json!({"tag": "t", "remove": true})),
            ("calendar", json!({"calendar": "Club", "visible": false})),
            ("calendar", json!({"calendar": "Club", "remove": true})),
            ("notes", json!({"path": "Essay", "pin": true})),
            ("notes", json!({"path": "School/", "kind": "folder"})),
        ] {
            let e = w.call(tool, args.clone()).unwrap_err();
            assert!(e.contains("turned off"), "{args}: {e}");
            assert!(w.0.toasts.pop().is_some_and(|t| t.text.starts_with("Blocked an assistant from")), "{args}");
        }
        // New ones are fine.
        w.ok("tasks", json!({"list": "New", "group": "Uni", "color": "blue"}));
        w.ok("tasks", json!({"list": "School/Tests"}));
        w.ok("notes", json!({"path": "School/New/", "kind": "folder"}));
        // Other notes stay as they are, even where a new folder takes over a link.
        w.0.notes.create_file("", "Index", "md", "[[New/]]\n").unwrap();
        w.0.notes.scan();
        w.ok("notes", json!({"path": "New/"}));
        assert_eq!(std::fs::read_to_string(w.1.join("Notes database/Index.md")).unwrap(), "[[New/]]\n");
        w.0.settings.mcp.tasks_add = false;
        assert!(w.call("tasks", json!({"list": "Another"})).is_err());
        assert!(help::of("tasks").contains("organize"));
    }

    #[test]
    fn everything_the_sidebar_shows_can_be_put_in_order() {
        let mut w = World::new("order");
        for list in ["Uni/Maths", "Uni/Physics", "Uni/History"] {
            let (group, name) = list.split_once('/').unwrap();
            w.ok("tasks", json!({"list": name, "group": group}));
        }
        w.ok("tasks", json!({"group": "Home"}));
        for folder in ["Tests", "Labs", "Reading"] {
            w.ok("tasks", json!({"list": "Maths", "folder": folder}));
        }
        let maths = w.list("Maths").id;
        let mut ids = Vec::new();
        for (i, title) in ["One", "Two", "Three", "Four"].into_iter().enumerate() {
            let mut t = model::Task::new(0, maths, title.to_owned());
            t.tags = vec![["exam", "lab", "quiz", "essay"][i].to_owned()];
            ids.push(w.0.store.insert_task(t));
        }
        let order = |w: &World| w.0.store.in_order(maths);

        // Tasks: those named first, the rest as they were; or behind one.
        assert_eq!(w.ok("tasks", json!({"list": "Maths", "order": [ids[2], format!("#{}", ids[1])]})), "Put 2 tasks of Maths in order");
        assert_eq!(order(&w), [ids[2], ids[1], ids[0], ids[3]]);
        w.ok("tasks", json!({"list": "Maths", "order": [ids[2]], "after": ids[3]}));
        assert_eq!(order(&w), [ids[1], ids[0], ids[3], ids[2]]);
        // The list may show another order, which the call can change too.
        w.0.settings.sort = SortBy::Due;
        assert!(w.ok("tasks", json!({"list": "Maths", "order": [ids[0]]})).contains("sorted by due date"));
        assert!(w.ok("tasks", json!({"list": "Maths", "order": [ids[0]], "sort": "manual"})).ends_with("it is sorted by manual"));
        assert_eq!(w.list("Maths").own.sort, Some(SortBy::Manual));
        w.ok("tasks", json!({"list": "Maths", "sort": ""}));
        assert_eq!(w.list("Maths").own.sort, None);

        w.ok("tasks", json!({"list": "Maths", "order": ["Labs"], "after": "Reading"}));
        assert_eq!(w.list("Maths").folders.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Tests", "Reading", "Labs"]);
        w.ok("tasks", json!({"group": "Uni", "order": ["History", "Maths"]}));
        let uni = w.list("Maths").folder;
        assert_eq!(w.0.store.lists_in(uni).iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["History", "Maths", "Physics"]);
        w.ok("tasks", json!({"order": "Home"}));
        assert_eq!(w.0.store.folders_sorted()[0].name, "Home");
        w.ok("tasks", json!({"order": ["#quiz", "#Exam"]}));
        assert_eq!(w.0.store.tags_sorted(), ["quiz", "exam", "essay", "lab"]);
        assert!(w.0.toasts.iter().any(|t| t.text.starts_with("Assistant: Put the tags in order")));

        for (args, why) in [
            (json!({"list": "Maths", "order": [ids[0], ids[0]]}), "twice"),
            (json!({"list": "Maths", "order": [ids[0]], "after": ids[0]}), "twice"),
            (json!({"list": "Physics", "order": [ids[0]]}), "isn't in the list Physics"),
            (json!({"list": "Maths", "order": [999_999]}), "No task #999999"),
            (json!({"list": "Maths", "order": ["Nope"]}), "No folder in Maths"),
            (json!({"list": "Maths", "order": []}), "can't be empty"),
            (json!({"list": "Maths/Labs", "order": [ids[0]], "sort": "manual"}), "give the list alone"),
            (json!({"group": "Uni", "order": ["Inbox"]}), "in Uni"),
            (json!({"order": ["Physics"]}), "To order lists, give group too"),
            (json!({"order": ["#nope"]}), "No tag"),
            (json!({"list": "Maths", "order": [ids[0]], "rename": "X"}), "doesn't go with rename"),
            (json!({"list": "Maths", "order": [ids[0]], "remove": true}), "remove goes alone"),
            (json!({"list": "Maths", "after": ids[0]}), "after goes with order"),
            (json!({"group": "Uni", "sort": "due"}), "sort goes with list"),
        ] {
            let e = w.call("tasks", args.clone()).unwrap_err();
            assert!(e.contains(why), "{args}: {e}");
        }
        w.0.settings.mcp.tasks_change = false;
        assert!(w.call("tasks", json!({"order": ["Home"]})).unwrap_err().contains("changing tasks"));

        for name in ["School", "Family"] {
            w.ok("calendar", json!({"calendar": name}));
        }
        w.ok("calendar", json!({"order": ["Family", "School"]}));
        let names: Vec<&str> = w.0.events.calendars_sorted().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(&names[..2], ["Family", "School"]);
        assert!(w.call("calendar", json!({"calendar": "School", "order": ["Family"]})).unwrap_err().contains("order goes alone"));
        w.0.settings.mcp.calendar_change = false;
        assert!(w.call("calendar", json!({"order": ["School"]})).unwrap_err().contains("changing events"));
    }
}
