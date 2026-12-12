use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use image::{ImageFormat, ImageReader, Limits};
use pulldown_cmark::{Event, LinkType, Parser, Tag};

use crate::permissions::policy::read::{Identity, is_secret_file};
use crate::talk::{input::MAX_BYTES, picture::Picture, references};

const UNAVAILABLE: &str = "a report picture must be a readable file in the agent's working folder";
const INVALID: &str =
    "a report picture must be a valid PNG, JPEG, GIF or WebP matching its extension";
const TOO_LARGE: &str = "report pictures together exceed 20 MiB";

pub(super) fn collect(
    body: &str,
    workdir: Option<&Path>,
    home: &Path,
) -> Result<(String, Vec<Picture>), &'static str> {
    let mut markdown = String::with_capacity(body.len());
    let mut images = Vec::new();
    let mut remaining = MAX_BYTES;
    let mut at = 0;
    for (event, span) in Parser::new(body).into_offset_iter() {
        let Event::Start(Tag::Image {
            link_type: LinkType::Inline,
            dest_url,
            ..
        }) = event
        else {
            continue;
        };
        if span.start < at || dest_url.starts_with("//") || url::Url::parse(&dest_url).is_ok() {
            continue;
        }
        if images.len() == references::MAX_REFERENCES {
            return Err("a report can hold up to 16 pictures");
        }
        let (label, source) = body[span.clone()].split_once("](").ok_or(INVALID)?;
        let suffix = source
            .trim_start()
            .strip_prefix(dest_url.as_ref())
            .ok_or(INVALID)?;
        let file = read(&dest_url, workdir.ok_or(UNAVAILABLE)?, home, remaining)?;
        remaining -= file.bytes.len();
        markdown.push_str(&body[at..span.start]);
        markdown.push_str(&format!("{label}](images/{}{suffix}", images.len()));
        images.push(file);
        at = span.end;
    }
    markdown.push_str(&body[at..]);
    Ok((markdown, images))
}

fn read(
    target: &str,
    workdir: &Path,
    home: &Path,
    remaining: usize,
) -> Result<Picture, &'static str> {
    let folder = fs::canonicalize(workdir).map_err(|_| UNAVAILABLE)?;
    let grant = references::granted(target, workdir, &folder, home).map_err(|_| UNAVAILABLE)?;
    if is_secret_file(&grant.resolved) {
        return Err(UNAVAILABLE);
    }
    if grant.identity.size > remaining as u64 {
        return Err(TOO_LARGE);
    }
    let format = ImageFormat::from_path(target).map_err(|_| INVALID)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err(INVALID);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(grant.resolved)
        .map_err(|_| UNAVAILABLE)?;
    let unchanged = |file: &fs::File| {
        file.metadata()
            .is_ok_and(|m| Identity::of(&m) == grant.identity)
    };
    if !unchanged(&file) {
        return Err(UNAVAILABLE);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(grant.identity.size + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if !unchanged(&file) || bytes.len() as u64 != grant.identity.size {
        return Err(UNAVAILABLE);
    }
    let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    reader.decode().map_err(|_| INVALID)?;
    Ok(Picture {
        media: format.to_mime_type(),
        bytes,
    })
}
