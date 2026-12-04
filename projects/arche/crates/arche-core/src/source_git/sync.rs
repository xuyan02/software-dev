use super::*;

impl Repository {
    fn sync_directories(
        &self,
        snapshot: &mut Snapshot,
        dir_paths: &BTreeSet<String>,
    ) -> Result<usize> {
        let technical = self.intern("technical")?;
        let root_list_qname = self.intern("technical/directory")?;
        let prefix = "technical/directory/";
        // Every directory entry is rebuilt below, so the old ones leave the table in one
        // pass: `positions` is what each path keeps, and the table is rebuilt whole rather
        // than by one `Snapshot::remove` per entry - each of those moves every entry behind
        // it, which made dropping D directories cost D times the table.
        let mut positions = HashMap::new();
        let mut kept: Vec<(SymbolHash, ObjectHash)> = Vec::with_capacity(snapshot.entries().len());
        for (qname, hash) in snapshot.entries() {
            let text = self.resolve(*qname)?;
            if !text.starts_with(prefix) {
                kept.push((*qname, *hash));
                continue;
            }
            if let Object::TechnicalDirectory(value) = self.read(*hash)? {
                positions.insert(text[prefix.len()..].to_owned(), value.position);
            }
        }

        // Each directory names its own parent, so the children are grouped in one pass over
        // the directories; asking every directory which of all the others names it as parent
        // compared each pair, i.e. D`*`D `parent_path` calls for D directories.
        let mut children_of: HashMap<&str, Vec<&str>> = HashMap::new();
        for path in dir_paths {
            if let Some(parent) = parent_path(path) {
                children_of.entry(parent).or_default().push(path.as_str());
            }
        }

        let mut dir_hashes = HashMap::new();
        // The entries this function publishes, collected and written into the table once: a
        // `Snapshot::insert` per entry would be an insertion into the middle of the table for
        // every directory and every child list.
        let mut added: Vec<(SymbolHash, ObjectHash)> = Vec::with_capacity(dir_paths.len() * 2);
        for path in dir_paths {
            let qname = self.intern(&format!("technical/directory/{path}"))?;
            let parent = match parent_path(path) {
                Some(parent) => self.intern(&format!("technical/directory/{parent}"))?,
                None => technical,
            };
            let position = positions.get(path).copied().unwrap_or(ObjectHash::ZERO);
            let object = Object::TechnicalDirectory(TechnicalDirectory {
                qname,
                name: self.intern(path.rsplit('/').next().unwrap_or(path))?,
                parent,
                source: SourcePath {
                    path: self.intern(path)?,
                },
                children: ObjectHash::ZERO,
                position,
            });
            let hash = self.save_object(&object)?;
            added.push((qname, hash));
            dir_hashes.insert(path.clone(), (qname, hash));
        }

        for path in dir_paths {
            let children = children_of
                .get(path.as_str())
                .map(|children| {
                    children
                        .iter()
                        .filter_map(|child| dir_hashes.get(*child).map(|(_, hash)| *hash))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if children.is_empty() {
                continue;
            }
            let (dir_qname, dir_hash) = dir_hashes[path];
            let list_qname = self.intern(&format!("{}/children", self.resolve(dir_qname)?))?;
            let list = Object::ObjectList(ObjectList {
                qname: list_qname,
                name: self.intern("children")?,
                parent: dir_qname,
                items: children,
            });
            let list_hash = self.save_object(&list)?;
            added.push((list_qname, list_hash));
            let mut directory = self.read(dir_hash)?;
            if let Object::TechnicalDirectory(value) = &mut directory {
                value.children = list_hash;
            }
            let hash = self.save_object(&directory)?;
            added.push((dir_qname, hash));
            dir_hashes.insert(path.clone(), (dir_qname, hash));
        }

        let roots = dir_paths
            .iter()
            .filter(|path| parent_path(path).is_none())
            .filter_map(|path| dir_hashes.get(path).map(|(_, hash)| *hash))
            .collect::<Vec<_>>();
        let root_list = Object::ObjectList(ObjectList {
            qname: root_list_qname,
            name: self.intern("directory")?,
            parent: technical,
            items: roots,
        });
        let root_list_hash = self.save_object(&root_list)?;
        added.push((root_list_qname, root_list_hash));
        // The root is read out of the table without its rebuilt directory entries, because
        // its own entry is replaced by the one added here.
        if let Some(root_hash) = kept
            .iter()
            .find(|(qname, _)| *qname == technical)
            .map(|(_, hash)| *hash)
        {
            let mut root = self.read(root_hash)?;
            if let Object::TechnicalRoot(value) = &mut root {
                value.directory = root_list_hash;
            }
            let hash = self.save_object(&root)?;
            added.push((technical, hash));
        }
        // What this function rebuilt comes first so that it wins the dedup for a qname an old
        // entry carries too (`technical` itself).
        *snapshot = Snapshot::from_entries(added.into_iter().chain(kept).collect());
        Ok(dir_hashes.len())
    }

    /// Tracked files in the current source checkout.
    pub fn source_ls(&self) -> Result<Vec<String>> {
        let worktree = self.source_worktree()?;
        let output = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["ls-files", "-z"])
            .output()
            .context("list source files")?;
        if !output.status.success() {
            bail!(
                "git ls-files failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let mut files = String::from_utf8(output.stdout)?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        files.sort();
        Ok(files)
    }

    /// Read one tracked file from the current source checkout.
    pub fn source_cat(&self, path: &str) -> Result<String> {
        let relative = Path::new(path);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            bail!("invalid source path: {path}");
        }
        let worktree = self.source_worktree()?;
        let full = worktree.join(relative);
        fs::read_to_string(&full).with_context(|| format!("read source file {}", full.display()))
    }

    pub fn source_sync(&self) -> Result<usize> {
        let _ = self.source_worktree()?;
        let output = self.source_git_bytes(self.root(), ["ls-files", "-z"])?;
        let mut snapshot = self.editable_worktree_snapshot()?;
        let files_qname = self.intern("technical/file")?;
        let files_hash = snapshot
            .get(files_qname)
            .context("technical/file list not found")?;
        let mut file_list = match self.read(files_hash)? {
            Object::ObjectList(value) => value,
            other => bail!("technical/file is {}", other.kind().name()),
        };
        let root_symbol = self.intern("root")?;
        let base_commit = snapshot
            .get(root_symbol)
            .and_then(|hash| self.read(hash).ok())
            .and_then(|object| match object {
                Object::Root(value) => Some(value.source_commit),
                _ => None,
            })
            .unwrap_or(GitCommit::ZERO);
        let head_commit = self.source_head_commit()?;
        let renames = if base_commit.is_zero() || base_commit == head_commit {
            HashMap::new()
        } else {
            self.source_renames(base_commit, head_commit)?
        };

        let mut tracked = BTreeSet::new();
        for chunk in output.split(|byte| *byte == 0) {
            if chunk.is_empty() {
                continue;
            }
            let path = std::str::from_utf8(chunk)?;
            if path.starts_with(".arche/") || path == ".arche" {
                continue;
            }
            tracked.insert(path.to_owned());
        }

        let mut dir_paths = BTreeSet::new();
        for path in &tracked {
            let mut parent = parent_path(path);
            while let Some(dir) = parent {
                dir_paths.insert(dir.to_owned());
                parent = parent_path(dir);
            }
        }
        self.sync_directories(&mut snapshot, &dir_paths)?;

        // A file's document fields are snapshot entries of their own
        // (`technical/file/<path>/position`, and the document objects below it), so a file
        // that leaves the source takes them with it, and one that is renamed carries them to
        // the new path. Deleting only the file object left the rest behind: `find_by_qname`
        // still answered them, every listing carried them into every transfer, and `gc` keeps
        // them because the worktree snapshot is a root.
        let renamed_from_paths = renames
            .values()
            .map(|old| format!("technical/file/{old}"))
            .collect::<HashSet<_>>();
        let mut removed_files = Vec::new();
        let mut dropped_items: HashSet<ObjectHash> = HashSet::new();
        // One pass over the table, rebuilt once: a `Snapshot::remove` per removed file moves
        // every entry behind it, so dropping R files used to cost R times the table.
        let mut kept: Vec<(SymbolHash, ObjectHash)> = Vec::with_capacity(snapshot.entries().len());
        for (qname, hash) in snapshot.entries() {
            let Ok(Object::TechnicalFile(file)) = self.read(*hash) else {
                kept.push((*qname, *hash));
                continue;
            };
            let path = self.resolve(file.source.path)?;
            let file_qname = self.resolve(file.qname)?;
            if tracked.contains(&path) {
                kept.push((*qname, *hash));
            } else if renamed_from_paths.contains(&file_qname) {
                // The path this file was renamed to is synced below and carries the old
                // file's document entries with it, so the object stays here until that loop
                // has read its `position` and named the move; deleting it now would make
                // every rename a deletion of what the old path held.
                kept.push((*qname, *hash));
            } else {
                dropped_items.insert(*hash);
                removed_files.push(file_qname);
            }
        }
        *snapshot = Snapshot::from_entries(kept);
        file_list.items.retain(|item| !dropped_items.contains(item));

        let mut renamed_files = Vec::new();
        // The file list is a set of hashes and `tracked` is a set of paths, so both sides are
        // one difference: the hashes this sync replaces and the hashes it adds are collected
        // and applied in one pass, instead of a `retain` and a `contains` over the whole list
        // per file.
        let mut replaced_items: HashSet<ObjectHash> = HashSet::new();
        let mut new_items: Vec<ObjectHash> = Vec::with_capacity(tracked.len());
        let mut count = 0;
        for path in &tracked {
            let qname_text = format!("technical/file/{path}");
            let qname = self.intern(&qname_text)?;
            let source_path = self.intern(path)?;
            let renamed_from = renames.get(path);
            let mut position = match snapshot.get(qname).and_then(|hash| self.read(hash).ok()) {
                Some(Object::TechnicalFile(value)) => value.position,
                _ => ObjectHash::ZERO,
            };
            if position.is_zero()
                && let Some(old_path) = renamed_from
            {
                let old_qname_text = format!("technical/file/{old_path}");
                let old_qname = self.intern(&old_qname_text)?;
                if let Some(old_hash) = snapshot.get(old_qname)
                    && let Object::TechnicalFile(old) = self.read(old_hash)?
                {
                    position = old.position;
                    replaced_items.insert(old_hash);
                    snapshot.remove(old_qname);
                    renamed_files.push((old_qname_text, qname_text.clone()));
                }
            }
            let file = Object::TechnicalFile(TechnicalFile {
                qname,
                name: self.intern(path.rsplit('/').next().unwrap_or(path))?,
                parent: files_qname,
                source: SourcePath { path: source_path },
                entities: ObjectHash::ZERO,
                position,
            });
            let hash = self.save_object(&file)?;
            if let Some(old) = snapshot.get(qname)
                && old != hash
            {
                replaced_items.insert(old);
            }
            new_items.push(hash);
            snapshot.insert(qname, hash);
            count += 1;
        }
        file_list
            .items
            .retain(|item| !replaced_items.contains(item));
        let mut listed: HashSet<ObjectHash> = file_list.items.iter().copied().collect();
        for hash in new_items {
            if listed.insert(hash) {
                file_list.items.push(hash);
            }
        }
        self.retarget_file_objects(&mut snapshot, &removed_files, &renamed_files)?;
        let files_hash = self.save_object(&Object::ObjectList(file_list))?;
        snapshot.insert(files_qname, files_hash);
        let technical = self.intern("technical")?;
        if let Some(root_hash) = snapshot.get(technical) {
            let mut root = self.read(root_hash)?;
            if let Object::TechnicalRoot(value) = &mut root {
                value.file = files_hash;
                let root_hash = self.save_object(&root)?;
                snapshot.insert(technical, root_hash);
            }
        }
        if let Some(root_hash) = snapshot.get(root_symbol) {
            let mut root = self.read(root_hash)?;
            if let Object::Root(value) = &mut root {
                value.source_commit = head_commit;
                let root_hash = self.save_object(&root)?;
                snapshot.insert(root_symbol, root_hash);
            }
        }
        self.write_snapshot(SnapshotName::Worktree, &snapshot)?;
        Ok(count)
    }

    /// Remove the objects a source file owns, or move them to the path it was renamed to.
    ///
    /// `removed` and `renamed` hold the files' own qnames (`technical/file/<path>`); what is
    /// moved is every snapshot entry under them, and the object is re-saved with its new qname
    /// because the qname is part of a record's content and therefore of the name it is stored
    /// under ([`Object::set_qname`]). One pass over the snapshot serves every file of the
    /// sync, so a run that removes or renames many files does not scan it once per file.
    fn retarget_file_objects(
        &self,
        snapshot: &mut Snapshot,
        removed: &[String],
        renamed: &[(String, String)],
    ) -> Result<()> {
        // Both lists hold whole qnames, and what they cover is what hangs below them
        // (`<qname>/...`), so a match is always on a `/` boundary of the entry's name: each
        // name is compared against the boundary prefixes it has, once, instead of against
        // every removed and renamed file. `{from}/` - the string the old test formatted for
        // every comparison - is not built at all.
        let removed_names: HashSet<&str> = removed.iter().map(String::as_str).collect();
        let renamed_from: HashMap<&str, &str> = renamed
            .iter()
            .map(|(from, to)| (from.as_str(), to.as_str()))
            .collect();
        let mut moves: Vec<(SymbolHash, Option<String>, ObjectHash)> = Vec::new();
        let mut kept: Vec<(SymbolHash, ObjectHash)> = Vec::with_capacity(snapshot.entries().len());
        for (qname, hash) in snapshot.entries() {
            let text = self.resolve(*qname)?;
            // The file object itself is the caller's: it is removed from the file list, or
            // re-created for the new path, in `source_sync`.
            if renamed_from.contains_key(text.as_str()) {
                kept.push((*qname, *hash));
                continue;
            }
            let mut target: Option<String> = None;
            let mut removed_here = removed_names.contains(text.as_str());
            for (index, _) in text.match_indices('/') {
                let prefix = &text[..index];
                if target.is_none()
                    && let Some(to) = renamed_from.get(prefix)
                {
                    target = Some(format!("{to}{}", &text[index..]));
                }
                if !removed_here && removed_names.contains(prefix) {
                    removed_here = true;
                }
            }
            match target {
                Some(target) => moves.push((*qname, Some(target), *hash)),
                None if removed_here => moves.push((*qname, None, *hash)),
                None => kept.push((*qname, *hash)),
            }
        }
        // Applied in one rebuild: the moved entries leave the table once and the objects they
        // are re-published as are added once, instead of a `Snapshot::remove` and a
        // `Snapshot::insert` - each a move of the whole table - per moved entry.
        let mut added: Vec<(SymbolHash, ObjectHash)> = Vec::with_capacity(moves.len());
        for (_, target, hash) in moves {
            let Some(target) = target else {
                continue;
            };
            let mut object = self.read(hash)?;
            let qname = self.intern(&target)?;
            object.set_qname(qname);
            let saved = self.save_object(&object)?;
            added.push((qname, saved));
        }
        *snapshot = Snapshot::from_entries(added.into_iter().chain(kept).collect());
        Ok(())
    }

    /// Stage a source file: the file object, the documents and topics it owns,
    /// the design objects that name it as their source, and the lists and
    /// directory objects that name any of those on the way up.
    ///
    /// One pass over the table both finds those seeds and records what the walk
    /// needs - each object's parent, the documents it holds and the objects that
    /// reference it - so the walk that follows is answered from memory and no
    /// object is decoded twice. The previous shape re-read and re-decoded every
    /// entry of the table on each of up to 64 rounds.
    pub fn add_file(&self, path: &str) -> Result<()> {
        let snapshot = self.worktree_snapshot()?;
        let file_qname = self.intern(&format!("technical/file/{path}"))?;
        let source_path = self.intern(path)?;
        let prefix = format!("{}/", self.resolve(file_qname)?);
        let entries = snapshot.entries();
        let mut held: Vec<Vec<ObjectHash>> = Vec::with_capacity(entries.len());
        let mut parents: Vec<SymbolHash> = Vec::with_capacity(entries.len());
        let mut lists: Vec<bool> = Vec::with_capacity(entries.len());
        let mut referrers: HashMap<ObjectHash, Vec<usize>> = HashMap::new();
        let mut by_hash: HashMap<ObjectHash, usize> = HashMap::with_capacity(entries.len());
        let mut by_qname: HashMap<SymbolHash, usize> = HashMap::with_capacity(entries.len());
        let mut selected: Vec<usize> = Vec::new();
        let mut picked: HashSet<usize> = HashSet::new();
        for (index, (qname, hash)) in entries.iter().enumerate() {
            by_hash.insert(*hash, index);
            by_qname.insert(*qname, index);
            let object = self.read(*hash)?;
            for value in object.references() {
                referrers.entry(value).or_default().push(index);
            }
            lists.push(matches!(
                object,
                Object::ObjectList(_) | Object::DocumentList(_) | Object::DocumentParagraphList(_)
            ));
            parents.push(object.parent());
            held.push(
                doc_fields(&object)
                    .into_iter()
                    .filter_map(|(_, value)| match value {
                        DocFieldValue::Ref(hash) if !hash.is_zero() => Some(hash),
                        _ => None,
                    })
                    .collect(),
            );
            // What the path names: its own object and what hangs below its
            // qname, plus the design objects whose source is this file. The
            // latter cannot be found by name - a class or a function is named
            // after itself, not after its file - which is why this pass reads
            // every object once.
            if (*qname == file_qname
                || object_file(&object) == Some(file_qname)
                || object_source_path(&object) == Some(source_path)
                || self.resolve(*qname)?.starts_with(&prefix))
                && picked.insert(index)
            {
                selected.push(index);
            }
        }
        // The walk: a selected object takes its parent and the documents it
        // holds, and every list that names it takes it.
        while let Some(index) = selected.pop() {
            let parent = parents[index];
            if !parent.is_zero()
                && let Some(&parent_index) = by_qname.get(&parent)
                && picked.insert(parent_index)
            {
                selected.push(parent_index);
            }
            for value in &held[index] {
                if let Some(&document) = by_hash.get(value)
                    && picked.insert(document)
                {
                    selected.push(document);
                }
            }
            if let Some(indices) = referrers.get(&entries[index].1) {
                for &referrer in indices {
                    if lists[referrer] && picked.insert(referrer) {
                        selected.push(referrer);
                    }
                }
            }
        }
        let mut qnames = picked
            .iter()
            .map(|index| self.resolve(entries[*index].0))
            .collect::<Result<Vec<_>>>()?;
        qnames.push("technical/file".to_owned());
        qnames.push("technical/directory".to_owned());
        qnames.push("technical".to_owned());
        let mut parent = parent_path(path);
        while let Some(dir) = parent {
            let qname = format!("technical/directory/{dir}");
            qnames.push(qname.clone());
            qnames.push(format!("{qname}/children"));
            parent = parent_path(dir);
        }
        self.add(&qnames)
    }

    pub fn add_directory(&self, path: &str) -> Result<()> {
        let qname = format!("technical/directory/{path}");
        if self
            .worktree_snapshot()?
            .get(SymbolHash::of(&qname))
            .is_none()
        {
            bail!("directory {path} is not tracked");
        }
        self.add(&[qname])
    }

    pub fn unstage_file(&self, path: &str) -> Result<()> {
        self.unstage(&[
            format!("technical/file/{path}"),
            "technical/file".to_owned(),
            "technical".to_owned(),
        ])
    }

    pub fn unstage_directory(&self, path: &str) -> Result<()> {
        self.unstage(&[
            format!("technical/directory/{path}"),
            "technical/file".to_owned(),
            "technical".to_owned(),
        ])
    }
}
