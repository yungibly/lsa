mod artwork;
mod cache;
mod cli;
mod columns;
mod display;
mod entry;
mod exif;
mod extended;
mod filetype;
mod grid;
#[cfg(target_os = "macos")]
mod imageio;
mod jpeg;
mod kitty;
mod layout;
mod metadata;
mod pool;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
mod poster;
mod preview;
#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
mod shared_thumbs;
mod sort;
mod style;
mod svg;
mod terminal;

use std::{
    collections::HashSet,
    ffi::OsString,
    io::{self, BufWriter, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
};

/// Only active ancestor directories retain pending child names. A deep tree
/// never consumes the call stack, and completed listings are released before
/// reading the next directory.
struct DirectoryFrame {
    path: PathBuf,
    children: std::vec::IntoIter<OsString>,
    identity: (u64, u64),
}

fn main() -> std::process::ExitCode {
    let opts = match cli::parse(std::env::args_os().skip(1)) {
        Ok(opts) => opts,
        Err(e) => {
            let _ = writeln!(io::stderr().lock(), "lsa: {e}\nTry lsa --help");
            return 2.into();
        }
    };
    let mut out = BufWriter::with_capacity(64 * 1024, io::stdout().lock());
    let result = run(&opts, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    });
    match result {
        Ok(code) => code.into(),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0.into(),
        Err(e) => {
            let _ = writeln!(io::stderr().lock(), "lsa: output: {e}");
            1.into()
        }
    }
}

fn run<W: Write>(opts: &cli::Options, out: &mut W) -> io::Result<u8> {
    if opts.help {
        write!(out, "{}", cli::HELP)?;
        return Ok(0);
    }
    if opts.version {
        writeln!(out, "lsa {}", env!("CARGO_PKG_VERSION"))?;
        return Ok(0);
    }
    if opts.clear_cache {
        let Some(path) = opts.cache_dir.clone().or_else(cache::default_directory) else {
            let _ = writeln!(
                io::stderr().lock(),
                "lsa: cache clear: no user cache directory; choose one with --cache-dir"
            );
            return Ok(1);
        };
        return match cache::clear(&path) {
            Ok(()) => {
                writeln!(out, "Thumbnail cache cleared.")?;
                Ok(0)
            }
            Err(error) => {
                let _ = writeln!(io::stderr().lock(), "lsa: cache clear: {error}");
                Ok(1)
            }
        };
    }
    let term = terminal::Terminal::detect(opts);
    let style = style::Style::detect(opts, &term);
    if let Some(notice) = opts.layout_notice() {
        let _ = writeln!(io::stderr().lock(), "lsa: {notice}");
    }
    if opts.diagnose {
        let cache_directory = match opts.cache_location() {
            cache::Location::Off => None,
            cache::Location::At(path) => Some(path.to_owned()),
            cache::Location::Default => cache::default_directory(),
        };
        writeln!(
            out,
            "stdout_tty={}\nterminal={}\nversion={}\ngeometry={}x{}\ncell_pixels={}x{}{}\nkitty={}\nreason={}\npreview_attempts={}\npreview_seconds={}\nimage_output_limit={}\nimage_placement_limit={}\ninput_limit={}\npixel_limit={}\ndecoder_alloc_limit={} (best effort)\ndecode_workers={}\nsystem_decoder={}\ncache={}\nterminal_validation=see docs/compatibility.md",
            term.tty,
            term.name,
            term.version,
            term.cols,
            term.rows,
            term.cell_width,
            term.cell_height,
            if term.estimated_cell {
                " (estimated)"
            } else {
                ""
            },
            term.kitty,
            term.reason,
            opts.preview_limit,
            opts.preview_time
                .map_or_else(|| "none".into(), |t| t.as_secs_f64().to_string()),
            preview::OUTPUT_LIMIT,
            preview::PLACEMENT_LIMIT,
            preview::INPUT_LIMIT,
            preview::PIXEL_LIMIT,
            preview::ALLOC_LIMIT,
            pool::workers(),
            if cfg!(target_os = "macos") {
                "ImageIO for JPEG, HEIF, AVIF, TIFF, JPEG XL, PSD and camera RAW"
            } else {
                "none"
            },
            match (opts.cache_location(), &cache_directory) {
                (_, None) => "off",
                (cache::Location::Default, _) => "user cache directory (not accessed by diagnose)",
                _ => "selected directory (not accessed by diagnose)",
            }
        )?;
        if let Some(path) = cache_directory {
            writeln!(
                out,
                "cache_directory={}\ncache_namespace={}\ncache_file_bytes_limit={}",
                display::escape(path.as_os_str()),
                cache::NAMESPACE,
                cache::STORAGE_LIMIT
            )?;
        }
    }
    let mut failed = false;
    let mut printed = false;
    let mut budget = preview::Budget::new(opts.preview_limit, opts.preview_time);
    let mut cache = cache::Cache::new(opts.cache_location());
    let mut art = preview::Artwork::default();
    let mut owners = metadata::FormatCache::default();
    let mut explained = opts.layout_notice().is_some();
    // `listing.dir` holds the entries (empty for file operands); `path` names
    // the listing in diagnostics.
    let mut render = |out: &mut W,
                      listing: &entry::Listing,
                      path: &std::ffi::OsStr,
                      choice: layout::Choice|
     -> io::Result<()> {
        let dir = &listing.dir;
        let entries = &listing.entries;
        let details = &listing.details;
        // An explicit grid request this terminal cannot show gets one notice.
        if choice.unavailable
            && !opts.diagnose
            && !explained
            && let Some(request) = opts.grid_request()
        {
            explained = true;
            let hint = if term.kitty {
                ""
            } else {
                "; --protocol=kitty forces Kitty graphics"
            };
            let _ = writeln!(
                io::stderr().lock(),
                "lsa: {request} ignored: {}{hint}",
                choice.reason
            );
        }
        if opts.diagnose {
            if let layout::Layout::Grid(g) = choice.layout {
                writeln!(
                    out,
                    "\ngrid_frame={}x{} cells\ngrid_pixels={}x{}\ngrid_columns={}",
                    g.image_cols, g.image_rows, g.width, g.height, g.columns
                )?;
            }
            return writeln!(
                out,
                "\npath={}\nentries={}\npreview_candidates={}\nlayout={}\nlayout_reason={}\ncolor={}\nicons={:?}",
                display::escape(path),
                entries.len(),
                entries.iter().filter(|e| e.candidate()).count(),
                choice.layout.name(),
                choice.reason,
                style.color,
                style.icons
            );
        }
        match choice.layout {
            layout::Layout::Grid(geometry) => grid::write(
                out,
                dir,
                entries,
                details,
                geometry,
                &style,
                preview::Previews {
                    term: &term,
                    budget: &mut budget,
                    cache: &mut cache,
                    art: &mut art,
                },
            ),
            layout::Layout::Columns => if opts.across {
                columns::Plan::across(entries, details, term.cols, &style)
            } else {
                columns::Plan::new(entries, details, term.cols, &style)
            }
            .write(out, dir, entries, details, &style),
            layout::Layout::Long => metadata::write(
                out,
                dir,
                listing.dirfd.as_ref(),
                entries,
                details,
                opts,
                &style,
                &mut owners,
                Some(preview::Previews {
                    term: &term,
                    budget: &mut budget,
                    cache: &mut cache,
                    art: &mut art,
                }),
            ),
            layout::Layout::Lines => entry::write_text(out, dir, entries, details, &style),
            layout::Layout::Commas => {
                columns::write_commas(out, dir, entries, details, term.cols, &style)
            }
        }
    };
    // Classification serves styling, layout and previews; plain pipes use none.
    let classify = term.tty || opts.diagnose || style.needs_mode();
    // Resolve every explicit operand before reading directory contents. Files
    // print together first, in the requested ordering, followed by directories.
    let mut files = entry::Listing::default();
    let mut directories = entry::Listing::default();
    let mut report = |errors: &[String]| {
        for error in errors {
            let _ = writeln!(io::stderr().lock(), "lsa: {error}");
            failed = true;
        }
    };
    for path in &opts.paths {
        let listing = entry::operand(path, opts, classify);
        report(&listing.errors);
        if listing.directory {
            directories.extend_entries(listing);
        } else {
            files.extend_entries(listing);
        }
    }
    if !files.entries.is_empty() {
        let choice = layout::choose(&files.entries, &term, opts);
        entry::prepare(
            &mut files,
            opts,
            choice.layout == layout::Layout::Long,
            !opts.diagnose && style.needs_mode(),
        );
        report(&files.errors);
        let label = if files.entries.len() == 1 {
            files.entries[0].name.as_os_str()
        } else {
            std::ffi::OsStr::new("(file operands)")
        };
        render(out, &files, label, choice)?;
        printed = true;
    }
    drop(files);
    entry::sort(&mut directories.entries, &directories.details, opts);
    let mut directories = directories.entries.into_iter();
    let mut frames: Vec<DirectoryFrame> = Vec::new();
    let mut ancestors = HashSet::new();
    'walk: loop {
        let path = loop {
            if let Some(frame) = frames.last_mut() {
                if let Some(name) = frame.children.next() {
                    break frame.path.join(name);
                }
                let finished = frames.pop().unwrap();
                ancestors.remove(&finished.identity);
            } else if let Some(directory) = directories.next() {
                break PathBuf::from(directory.name);
            } else {
                break 'walk;
            }
        };
        let (identity, dirfd) = if opts.recursive {
            match entry::open_directory(&path).and_then(|fd| {
                let meta = fd.metadata()?;
                Ok((fd, (meta.dev(), meta.ino())))
            }) {
                Ok((fd, identity)) => {
                    if ancestors.contains(&identity) {
                        report(&[format!(
                            "{}: recursive directory cycle",
                            display::escape(path.as_os_str())
                        )]);
                        continue;
                    }
                    (Some(identity), Some(fd))
                }
                Err(error) => {
                    report(&[format!("{}: {error}", display::escape(path.as_os_str()))]);
                    continue;
                }
            }
        } else {
            (None, None)
        };
        let mut listing = entry::read_directory(&path, dirfd, opts, classify);
        let choice = if listing.valid {
            if style.needs_mode() || term.kitty {
                entry::resolve_links(&mut listing);
            }
            let choice = layout::choose(&listing.entries, &term, opts);
            entry::prepare(
                &mut listing,
                opts,
                choice.layout == layout::Layout::Long,
                !opts.diagnose && style.needs_mode(),
            );
            Some(choice)
        } else {
            None
        };
        report(&listing.errors);
        let Some(choice) = choice else {
            continue;
        };
        if (opts.paths.len() > 1 || opts.recursive) && !opts.diagnose {
            if printed {
                writeln!(out)?;
            }
            style.paint(out, "1;34", &display::escape(path.as_os_str()))?;
            writeln!(out, ":")?;
        }
        render(out, &listing, path.as_os_str(), choice)?;
        printed = true;
        if let Some(identity) = identity {
            let children: Vec<_> = listing
                .entries
                .into_iter()
                .filter(|entry| {
                    entry.kind == entry::Kind::Directory && entry.name != "." && entry.name != ".."
                })
                .map(|entry| entry.name)
                .collect();
            if !children.is_empty() {
                ancestors.insert(identity);
                frames.push(DirectoryFrame {
                    path,
                    children: children.into_iter(),
                    identity,
                });
            }
        }
    }
    if opts.cache_stats {
        out.flush()?;
        let stats = &cache.stats;
        let _ = writeln!(
            io::stderr().lock(),
            "lsa: cache: {} hits, {} misses, {} writes, {} errors",
            stats.hits,
            stats.misses,
            stats.writes,
            stats.errors
        );
    }
    Ok(u8::from(failed))
}
