//! Rename with a check (task 14a, V6). The edit gives the new name to each saved place that names the target with its
//! spelling. The facts prove most renames (`proof`). For each other one, the compiler checks the edit in a copy of the
//! project (`ops::edit::candidate`), and the facts of that check must hold each saved reference at its moved place with
//! its moved target. So a rename that the client gets compiles, and no name of the project takes another meaning. That
//! check runs only the code that the next save runs, and shares each result with it. A host that keeps no process from
//! the saved files (`process::protects_saved_contents`) declines a rename that needs such code. A place that the facts
//! miss fails that compile, and the rename declines with the error of rustc.
//!
//! A field shorthand keeps the other of its two names: `field` becomes `new: field` for the field, and `field: new` for
//! its value or its binding. The file of a module moves with its name.

use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
};

use rsc_syntax::Kind;

use super::{
    Answer, Asked, Changes, Facts, Located, Open, declined,
    edit::{Change, attributes, foreign, item, spellings},
    opened, path,
    proof::bare,
};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::Failure,
    evidence::collected::{Collected, Place, Target},
    format::edits,
    ops::{
        edit::{Purpose, candidate},
        query::Request,
    },
    project,
    store::Store,
    sys::rt,
    toolchain::Mode,
};

/// A name that a rename can change.
pub(crate) struct Renamable {
    /// The place of the name at the position.
    pub(crate) name: Located,
    /// The file of its definition. A local or a generic parameter has none, because no other item can name it.
    pub(crate) definition: Option<PathBuf>,
    /// The place of the name in its definition.
    pub(super) declared: Located,
    /// The kind of its definition, or `binding`.
    pub(super) kind: &'static str,
    /// A place of the target also names something else, such as a function and a module that one `use` brings, or a field
    /// and the method that a derive gives it.
    pub(super) mixed: bool,
    /// Each saved place that names the target, with its definition.
    pub(super) places: Vec<Located>,
    /// The file of a module that has its own file with its name. A `#[path]` attribute gives the file its own name.
    pub(super) module: Option<PathBuf>,
}

/// A renamed place. The edit of a field shorthand starts at `from`, before the `ref` and `mut` of a binding, with the
/// name of the field. Each edit ends with the name of the value.
struct Edited {
    /// The saved bytes of the name.
    name: Range<usize>,
    from: usize,
    /// The length of the name of the field, for a shorthand.
    field: Option<usize>,
    /// The length of the name of the value.
    value: usize,
}

impl Edited {
    /// The count of bytes that the edit adds: `: ` follows the name of a field.
    fn grown(&self) -> isize {
        (self.field.map_or(0, |field| field + 2) + self.value).cast_signed() - self.name.len().cast_signed()
    }
}

/// The edit of a rename.
pub(crate) struct Rename {
    /// Each place that changes, with its new text, in the order of the files.
    pub(crate) places: Vec<(Located, String)>,
    /// Each file or directory that moves after those changes, with its new path: the file of a renamed module, and the
    /// directory of its child modules.
    pub(crate) moves: Vec<(PathBuf, PathBuf)>,
}

/// The renamed places of each file, in order.
type Moved = BTreeMap<PathBuf, Vec<Edited>>;

/// A place: the path of its file after the rename, and its bytes.
type Spot<'a> = (&'a Path, usize, usize);

/// A reference and its target. A definition with no place has its kind and its name.
type Named<'a> = (Spot<'a>, Result<Spot<'a>, (&'a str, &'a str)>);

impl Facts {
    /// The name at byte `at` of `file` that a rename can change, among the documents `open`.
    ///
    /// # Errors
    ///
    /// SR8302 for an open document with unsaved bytes, a position with no name, a name that another crate defines, and
    /// each decline of a reference request.
    pub(crate) async fn renamable(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, at): (&Path, usize),
    ) -> Result<Renamable, Diagnostic> {
        let named: Vec<&Path> = open.iter().map(|&(path, ..)| path).collect();
        let mut changes = Changes::new();
        self.changes(runtime, open, &named, &mut changes).await;
        if let Some((edited, _)) = (changes.iter()).find(|(_, change)| !matches!(change, Change::Same)) {
            let shown = edited.strip_prefix(&self.root).unwrap_or(edited).display();
            return Err(declined(&format!("{shown} has unsaved bytes")).help("save each open document, then rename"));
        }
        let references = Asked::References(true);
        let saved = self.saved(runtime, (file, opened(open, file), at), references, false, None);
        let Answer::Places(places) = saved.await? else {
            return Err(declined("no name is at this position"));
        };
        let found = u32::try_from(at).map_or_else(|_| Vec::new(), |at| self.found(file, at, false));
        let Some(&(collected, place, target)) = found.first() else {
            return Err(declined("no name is at this position"));
        };
        let mut module = None;
        let (kind, declared, own) = match target {
            Target::Binding(index) => {
                let own = found.iter().map(|&(held, _, target)| (held, vec![target]));
                let place = collected.bindings[index as usize].place;
                ("binding", self.located(collected, place), own.collect::<Vec<_>>())
            }
            Target::Definition(index) => {
                let (holder, definition) = self.best(collected, &collected.definitions[index as usize]);
                let place = definition.name_place.filter(|_| definition.local);
                let place = place.ok_or_else(|| declined("another crate defines this name"))?;
                let body = definition
                    .head
                    .filter(|head| definition.kind == "module" && head.file != place.file);
                module = body.map(|body| self.located(holder, body).file);
                let own = (self.same(holder, definition).into_iter())
                    .map(|(held, indices)| (held, indices.into_iter().map(Target::Definition).collect()));
                (definition.kind, self.located(holder, place), own.collect())
            }
        };
        if matches!(kind, "function" | "static" | "module") {
            let (path, symbol) = self.outside(runtime, &declared).await;
            if symbol {
                return Err(
                    declined("an `extern` block declares this name, and the linker finds it by its spelling")
                        .help("add `#[link_name]` with the present name, then rename"),
                );
            }
            module = module.filter(|_| !path);
        }
        // A shorthand names a field and its value, which the edit tells apart. One token of a macro call gives both to
        // the field alone.
        let mut mixed = own.iter().any(|(held, own)| {
            (own.iter()).any(
                |target| matches!(target, Target::Definition(index) if held.definitions[*index as usize].kind != kind),
            )
        });
        mixed |= places.iter().any(|place| {
            self.placed(&place.file, &place.range).any(|(held, at)| {
                let own = own.iter().find(|(owner, _)| std::ptr::eq(*owner, held));
                let other = |target: &Target| own.is_none_or(|(_, own)| !own.contains(target));
                let told = held.shorthand(at) && (kind == "field" || !held.doubled(at));
                held.named(at).iter().any(other) && !told
            })
        });
        Ok(Renamable {
            name: self.located(collected, place),
            definition: (kind != "binding" && !kind.ends_with("-parameter")).then(|| declared.file.clone()),
            declared,
            kind,
            mixed,
            places,
            module,
        })
    }

    /// What the name of the item that `declared` names does outside the code: whether a `#[path]` attribute gives the
    /// file of that module, and whether the name is the symbol of an item in an `extern` block.
    async fn outside(&self, runtime: &rt::Context, declared: &Located) -> (bool, bool) {
        let (_, read) = runtime.read(declared.file.clone()).await;
        let Some(bytes) = read.ok().and_then(|(_, bytes)| bytes) else {
            return (false, false);
        };
        let tree = rsc_syntax::parse(&bytes, project::syntax(self.edition(&declared.file)));
        let has = |name: &[u8]| {
            let named = |attribute| spellings(attribute).next().is_some_and(|word| word == name);
            item(&tree, &declared.range).is_some_and(|item| attributes(item).any(named))
        };
        (has(b"path"), foreign(&tree, &declared.range) && !has(b"link_name"))
    }

    /// What moves when the module `old` with the file `body` gets the name `new`: its file, and the directory of its
    /// child modules or of its `mod.rs`.
    fn moves(&self, body: &Path, old: &str, new: &str) -> Vec<(PathBuf, PathBuf)> {
        let inside = body.file_name().is_some_and(|name| name == "mod.rs");
        let dir = match inside {
            true => body.parent().unwrap_or(body).to_owned(),
            false => body.with_extension(""),
        };
        if dir.file_name().is_none_or(|name| *name != *bare(old)) {
            return Vec::new();
        }
        let to = dir.with_file_name(bare(new));
        let mut moves = Vec::new();
        if !inside {
            moves.push((body.to_owned(), to.with_extension("rs")));
        }
        if self.files.keys().any(|file| file.starts_with(&dir)) {
            moves.push((dir, to));
        }
        moves
    }

    /// Whether a result holds a field shorthand at `place`.
    fn shorthand(&self, place: &Located) -> bool {
        (self.placed(&place.file, &place.range)).any(|(held, at)| held.shorthand(at))
    }

    /// Whether one token of a macro call gives the field and its value at `place` ([`Collected::doubled`]).
    pub(super) fn doubled(&self, place: &Located) -> bool {
        (self.placed(&place.file, &place.range)).any(|(held, at)| held.doubled(at))
    }

    /// The line and the columns of byte `at` of `file`, from the lines of a result that holds the file.
    fn point(&self, file: &Path, at: usize) -> Option<(usize, usize, usize)> {
        let &(unit, index) = self.files.get(file)?.first()?;
        let lines = self.known.get(unit)?.collected()?.files.get(index as usize)?;
        Some(lines.point(u32::try_from(at).ok()?))
    }

    /// These facts for the plan of `file` and of the directories `others`, with each member that can name an item of
    /// the package of the file `definition`. Runs the saved check of that plan one time when a unit of it has no result.
    ///
    /// # Errors
    ///
    /// Those of [`Self::read`].
    pub(crate) async fn widened(
        mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        (file, others): (&Path, &[PathBuf]),
        definition: &Path,
    ) -> Result<Self, Failure> {
        let Some(root) = self.key.as_ref().map(|key| key.0.clone()) else {
            return Ok(self);
        };
        let start = definition.parent().unwrap_or(definition);
        let mut wide = super::super::dependents(runtime, &mut self.engine, &root, start).await?;
        wide.push(start.to_owned());
        wide.extend_from_slice(others);
        wide.sort_unstable();
        wide.dedup();
        let mut facts = Self::read(Some(self), runtime, request, (file, &wide)).await?;
        if facts.known.iter().any(|known| known.record.producer.is_none()) {
            let saved = Request {
                start: file.parent().unwrap_or(file),
                ..*request
            };
            // The future of a build is large, so the heap holds it, and the request future stays small. The next read
            // tells a check that failed: a unit of it still has no result.
            drop(Box::pin(super::super::checked(runtime, &saved, &wide, None, None)).await);
            facts.checked();
            facts = Self::read(Some(facts), runtime, request, (file, &wide)).await?;
        }
        // The proof of a member reads the public names of each linked crate.
        facts.publish(runtime, &request.env.vars).await;
        Ok(facts)
    }

    /// The edit that gives `target` the name `new`, after its proof from the facts ([`Self::unproved`]) or its check by
    /// the compiler. A place with another spelling, such as `Self` or the name of an import with `as`, keeps its text.
    /// `movable` tells whether the client can move a file.
    ///
    /// # Errors
    ///
    /// SR8302 when a crate that can name the target has no passed check, when `new` is no identifier, when a client that
    /// moves no file renames a module with a file, when the renamed code does not compile, and when a name of the project
    /// has another target after the rename. Also the errors of [`candidate`].
    pub(crate) async fn rename(
        &self,
        runtime: &rt::Context,
        request: &Request<'_>,
        target: Renamable,
        (new, movable): (&str, bool),
    ) -> Result<Rename, Diagnostic> {
        if self.key.is_none() {
            return Err(declined("no current check result holds this file"));
        }
        if self.partial() || self.known.iter().any(|known| known.record.producer.is_none()) {
            return Err(declined("no passed check covers each crate that can name this item")
                .help("run `sr check`, correct its errors, then rename"));
        }
        let file = &target.name.file;
        // Each crate that takes the new name reads it in its own edition.
        let identifier = |file: &Path| {
            let first = rsc_syntax::lex(new.as_bytes(), project::syntax(self.edition(file))).next();
            let name = first.is_some_and(|token| {
                matches!(token.kind, Kind::Ident | Kind::RawIdent)
                    && token.error.is_none()
                    && token.range.len() == new.len()
                    && new != "_"
            });
            name.then_some(())
                .ok_or_else(|| declined("the new name is no identifier"))
        };
        identifier(file)?;
        let read = async |file: &Path| {
            let (_, read) = runtime.read(file.to_owned()).await;
            (read.ok().and_then(|(_, bytes)| bytes)).ok_or_else(|| declined("cannot read a file of this name"))
        };
        let unreadable = || declined("the facts do not hold the bytes of a file of this name");
        let old = read(file).await?;
        let old = (old.get(target.name.range.clone()))
            .and_then(|name| str::from_utf8(name).ok())
            .ok_or_else(unreadable)?;
        let (mut kept, mut texts, mut moved) = (Vec::new(), BTreeMap::new(), Moved::new());
        for group in target.places.chunk_by(|a, b| a.file == b.file) {
            let file = &group[0].file;
            let saved = read(file).await?;
            let named: Vec<&Located> = (group.iter())
                .filter(|place| {
                    let word = saved.get(place.range.clone()).map(str::from_utf8);
                    word.is_some_and(|word| word.is_ok_and(|word| bare(word) == bare(old)))
                })
                .collect();
            if named.is_empty() || old == new {
                continue;
            }
            if !file.starts_with(&self.root) || file.starts_with(&self.store) {
                return Err(declined("a place of this name is outside the project"));
            }
            identifier(file)?;
            let (mut text, mut copied, mut places) = (Vec::with_capacity(saved.len()), 0, Vec::new());
            let mut bound = None;
            for place in named {
                let Range { start, end } = place.range.clone();
                // A field shorthand keeps the other of its two names. Its edit starts before the keywords of a binding.
                // A token of a macro call that gives both names takes the new one alone.
                let short = self.shorthand(place) && !(target.kind == "field" && self.doubled(place));
                let from = match short {
                    true => {
                        let bound = bound.get_or_insert_with(|| keywords(&saved, project::syntax(self.edition(file))));
                        bound.get(&start).copied().unwrap_or(start)
                    }
                    false => start,
                };
                let word = saved.get(start..end).ok_or_else(unreadable)?;
                let (field, value) = match (short, target.kind == "field") {
                    (false, _) => (None, new.as_bytes()),
                    (true, true) => (Some(new.as_bytes()), word),
                    (true, false) => (Some(word), new.as_bytes()),
                };
                let mut written = Vec::new();
                if let Some(field) = field {
                    written.extend_from_slice(field);
                    written.extend_from_slice(b": ");
                    written.extend_from_slice(saved.get(from..start).ok_or_else(unreadable)?);
                }
                written.extend_from_slice(value);
                text.extend_from_slice(saved.get(copied..from).ok_or_else(unreadable)?);
                text.extend_from_slice(&written);
                copied = end;
                places.push(Edited {
                    name: start..end,
                    from,
                    field: field.map(<[u8]>::len),
                    value: value.len(),
                });
                let mut located = place.clone();
                if from < start {
                    located.range.start = from;
                    located.points[0] = self.point(file, from).ok_or_else(unreadable)?;
                }
                kept.push((located, String::from_utf8(written).map_err(|_| unreadable())?));
            }
            text.extend_from_slice(saved.get(copied..).ok_or_else(unreadable)?);
            texts.insert(file.clone(), (Sha256::of(&saved), text));
            moved.insert(file.clone(), places);
        }
        if texts.is_empty() {
            return Ok(Rename {
                places: kept,
                moves: Vec::new(),
            });
        }
        let moves = (target.module.as_deref()).map_or_else(Vec::new, |body| self.moves(body, old, new));
        if !moves.is_empty() && !movable {
            return Err(declined(
                "this rename moves the file of a module, which this editor does not support",
            ));
        }
        for (from, to) in &moves {
            if runtime.list(to.clone()).await.1.is_ok() || read(to).await.is_ok() {
                return Err(
                    declined("a file or a directory has the new name of the module").help("select another name")
                );
            }
            for file in self.files.keys().filter(|file| file.starts_with(from)) {
                if !texts.contains_key(file) {
                    let saved = read(file).await?;
                    texts.insert(file.clone(), (Sha256::of(&saved), saved.to_vec()));
                }
            }
        }
        let Some(reason) = self.unproved(runtime, &target, (old, new)).await else {
            return Ok(Rename { places: kept, moves });
        };
        let mut edits = Vec::new();
        for (file, (base, text)) in texts {
            let to = after(&moves, &file);
            let (Some(path), Some(new), Ok(content)) = (file.to_str(), to.to_str(), String::from_utf8(text)) else {
                return Err(declined("a file of this name has a path or a text that is not UTF-8"));
            };
            let stays = file == to;
            if !stays {
                edits.push(edits::Edit {
                    path: path.to_owned(),
                    base: Some(base),
                    content: None,
                });
            }
            edits.push(edits::Edit {
                path: new.to_owned(),
                base: stays.then_some(base),
                content: Some(content),
            });
        }
        let copy = Request {
            start: file.parent().unwrap_or(file),
            ..*request
        };
        match self.compiled(runtime, &copy, edits, (&moved, &moves)).await {
            Ok(()) => Ok(Rename { places: kept, moves }),
            // The host cannot check this copy, so the client gets the reason that needs the check.
            Err(error) if error.code == "SR5038" => {
                let note = error.notes.first().map_or_else(String::new, |note| format!(": {note}"));
                let reason = format!(
                    "{reason}. The compiler must check this rename, and {}{note}",
                    error.message
                );
                Err(declined(&reason).help("select another name"))
            }
            Err(error) => Err(error),
        }
    }

    /// Compiles `edits` in a copy of the project. Each saved reference must then be at its moved place with its moved
    /// target, after the renamed places `moved` and the moved files `moves`.
    ///
    /// # Errors
    ///
    /// SR8302 when the renamed code does not compile, and when a name has another target. Also the errors of
    /// [`candidate`].
    async fn compiled(
        &self,
        runtime: &rt::Context,
        request: &Request<'_>,
        edits: Vec<edits::Edit>,
        (moved, moves): (&Moved, &[(PathBuf, PathBuf)]),
    ) -> Result<(), Diagnostic> {
        let Some((_, plan, _)) = &self.key else {
            return Err(declined("no current check result holds this file"));
        };
        // The heap holds the future of this build too.
        let build = candidate(
            runtime,
            request,
            (plan, Mode::Check, None),
            (edits, Purpose::Rename),
            (false, None),
        );
        let answer = Box::pin(build).await;
        let (build, checked) = (answer.result)
            .map_err(|errors| (errors.into_iter().next()).unwrap_or_else(|| declined("the candidate check failed")))?;
        let outcome = match &build.outcome {
            Ok(outcome) if checked.passed => outcome,
            _ => {
                let error = (build.report.rendered.iter()).find(|given| given.reported.is_error());
                let compiled = error.map(|given| {
                    let at = given.reported.primary();
                    let at = at.map_or_else(String::new, |span| format!("{}:{}: ", span.file, span.line));
                    format!(": {at}{}", given.reported.message())
                });
                // A build script can fail too, with no error of rustc.
                let failed = || Some(format!(": {}", build.outcome.as_ref().err()?.first()?.message));
                let reason = compiled.or_else(failed).unwrap_or_default();
                return Err(declined(&format!("the renamed code does not compile{reason}"))
                    .help("this rename needs an edit that the saved check does not give"));
            }
        };
        // The facts that the check of the copy wrote for each unit with saved facts.
        let store = Store::new(self.store.clone());
        let units: Vec<(usize, Option<PathBuf>)> = (self.known.iter().enumerate())
            .filter(|(_, known)| known.collected().is_some())
            .map(|(unit, known)| {
                let done = (outcome.actions.iter().flatten()).find(|done| done.unit == known.record.unit && !done.run);
                (unit, done.map(|done| store.path(&done.dir)))
            })
            .collect();
        let decode = move || {
            let facts = |dir: PathBuf| Collected::file(&Collected::find(&dir)?);
            (units.into_iter())
                .map(|(unit, dir)| (unit, dir.and_then(facts)))
                .collect::<Vec<_>>()
        };
        for (unit, renamed) in runtime.blocking(0, decode).await {
            let known = &self.known[unit];
            let same = (known.collected().zip(renamed.as_ref())).is_some_and(|(saved, renamed)| {
                let files = |held: &Collected, moves: &[(PathBuf, PathBuf)]| -> Vec<PathBuf> {
                    let files = held
                        .files
                        .iter()
                        .map(|file| path(&self.root, &self.packages, &file.name));
                    files.map(|file| after(moves, &file)).collect()
                };
                let (before, now) = (files(saved, moves), files(renamed, &[]));
                self.targets(saved, &before, Some(moved)) == self.targets(renamed, &now, None)
            });
            if !same {
                let reason = match renamed {
                    Some(_) => "the new name gives another meaning to a name of the crate",
                    None => "the check of the renamed code gave no facts for the crate",
                };
                return Err(declined(&format!("{reason} `{}`", known.record.krate)).help("select another name"));
            }
        }
        Ok(())
    }

    /// Each reference of `collected` with its target, in order: each place by the path of its file in `files` and its
    /// bytes after the renamed places `moved`.
    fn targets<'a>(&self, collected: &'a Collected, files: &'a [PathBuf], moved: Option<&Moved>) -> Vec<Named<'a>> {
        // The renamed places of each file of the facts, each with the bytes that the edit adds through its end.
        let moved: Vec<Vec<(&Edited, isize)>> = (collected.files.iter())
            .map(|file| {
                let places = moved.and_then(|moved| moved.get(&path(&self.root, &self.packages, &file.name)));
                let mut grown = 0;
                (places.into_iter().flatten())
                    .map(|edited| {
                        grown += edited.grown();
                        (edited, grown)
                    })
                    .collect()
            })
            .collect();
        // The place of a name, or with `field` of the name of a field.
        let spot = |place: Place, field: bool| {
            let (start, end) = (place.start as usize, place.end as usize);
            let name = files[place.file as usize].as_path();
            // The last renamed place that ends at or before this end moves it.
            let moved = &moved[place.file as usize];
            let last = moved
                .partition_point(|(edited, _)| edited.name.end <= end)
                .checked_sub(1);
            let last = last.map(|last| moved[last]);
            let held = last.filter(|(edited, _)| edited.name == (start..end));
            // The name of the field of a renamed shorthand starts its edit.
            let first = held.and_then(|(edited, grown)| {
                let length = edited.field.filter(|_| field)?;
                Some((edited.from.saturating_add_signed(grown - edited.grown()), length))
            });
            if let Some((start, length)) = first {
                return (name, start, start + length);
            }
            // Each other renamed name ends its edit, with its new length.
            let length = held.map_or_else(|| end.saturating_sub(start), |(edited, _)| edited.value);
            let end = end.saturating_add_signed(last.map_or(0, |(_, grown)| grown));
            (name, end.saturating_sub(length), end)
        };
        let renamed = |place: Place| {
            let places = &moved[place.file as usize];
            let at = places.binary_search_by_key(&(place.start as usize), |(edited, _)| edited.name.start);
            Some(places[at.ok()?].0).filter(|edited| edited.name.end == place.end as usize)
        };
        let mut named: Vec<_> = (collected.references.iter())
            .filter_map(|reference| {
                let (place, external) = match reference.target {
                    Target::Binding(index) => (Some(collected.bindings[index as usize].place), ("", "")),
                    Target::Definition(index) => {
                        let definition = &collected.definitions[index as usize];
                        (definition.name_place, (definition.kind, definition.name.as_str()))
                    }
                };
                // One `use` can bring an item that keeps its name, such as a module beside its function. The new name no
                // longer brings that item, and each use of it is a reference of its own.
                if renamed(reference.place).is_some_and(|edited| edited.field.is_none())
                    && place.and_then(renamed).is_none()
                {
                    return None;
                }
                let target = place.map(|place| spot(place, false)).ok_or(external);
                Some((spot(reference.place, collected.field(reference.target)), target))
            })
            .collect();
        named.sort_unstable();
        named
    }
}

/// The path of `file` after `moves`.
fn after(moves: &[(PathBuf, PathBuf)], file: &Path) -> PathBuf {
    let moved = |(from, to): &(PathBuf, PathBuf)| {
        let rest = file.strip_prefix(from).ok()?;
        // A join with no name adds a separator.
        Some(if rest.as_os_str().is_empty() {
            to.clone()
        } else {
            to.join(rest)
        })
    };
    moves.iter().find_map(moved).unwrap_or_else(|| file.to_owned())
}

/// The first byte of the `ref` and the `mut` before a binding of `text`, by the first byte of each such binding.
fn keywords(text: &[u8], edition: rsc_syntax::Edition) -> BTreeMap<usize, usize> {
    let (mut found, mut first) = (BTreeMap::new(), None);
    for token in rsc_syntax::lex(text, edition) {
        match token.kind {
            Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_) => {}
            Kind::Keyword if matches!(text.get(token.range.clone()), Some(b"ref" | b"mut")) => {
                first.get_or_insert(token.range.start);
            }
            _ => {
                if let Some(first) = first.take() {
                    found.insert(token.range.start, first);
                }
            }
        }
    }
    found
}
