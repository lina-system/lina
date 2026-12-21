use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use image::{ImageFormat, ImageReader, Limits};
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Parser, Tag, TagEnd};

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
    let mut images = Vec::new();
    let mut remaining = MAX_BYTES;
    let markdown = rewrite(body, |path| {
        let position = images.len();
        if position == references::MAX_REFERENCES {
            return Err("a report can hold up to 16 pictures");
        }
        let file = read(path, workdir.ok_or(UNAVAILABLE)?, home, remaining)?;
        remaining -= file.bytes.len();
        images.push(file);
        Ok(position)
    })?;
    Ok((markdown, images))
}

fn rewrite(
    body: &str,
    mut save: impl FnMut(&str) -> Result<usize, &'static str>,
) -> Result<String, &'static str> {
    let mut markdown = String::with_capacity(body.len());
    let mut at = 0;
    let mut stack = vec![(0, Parser::new(body).into_offset_iter())];
    while let Some((base, events)) = stack.last_mut() {
        let base = *base;
        let Some((event, span)) = events.next() else {
            stack.pop();
            continue;
        };
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info)))
                if matches!(
                    info.split_whitespace().next(),
                    Some("lina:fold" | "lina:callout")
                ) =>
            {
                let content = events
                    .by_ref()
                    .take_while(|(event, _)| !matches!(event, Event::End(TagEnd::CodeBlock)))
                    .map(|(_, range)| range)
                    .reduce(|first, last| first.start..last.end);
                if let Some(range) = content {
                    let start = base + range.start;
                    let inner = &body[start..base + range.end];
                    stack.push((start, Parser::new(inner).into_offset_iter()));
                }
            }
            Event::Start(Tag::Image {
                link_type: LinkType::Inline,
                dest_url,
                ..
            }) => {
                let label_end = events
                    .by_ref()
                    .take_while(|(event, range)| {
                        !matches!(event, Event::End(TagEnd::Image)) || *range != span
                    })
                    .map(|(_, range)| range.end)
                    .last()
                    .unwrap_or(span.start + 2);
                if dest_url.starts_with("//") || url::Url::parse(&dest_url).is_ok() {
                    continue;
                }
                let end = base + span.end;
                let (_, source) = body[base + label_end..end]
                    .split_once("](")
                    .ok_or(INVALID)?;
                let source = source.trim_ascii_start();
                let start = end - source.len();
                let len = destination_len(source)?;
                markdown.push_str(&body[at..start]);
                markdown.push_str(&format!("images/{}", save(&dest_url)?));
                at = start + len;
            }
            _ => {}
        }
    }
    markdown.push_str(&body[at..]);
    Ok(markdown)
}

fn destination_len(source: &str) -> Result<usize, &'static str> {
    let raw = source.strip_suffix(')').ok_or(INVALID)?;
    if !raw.starts_with('<') {
        return Ok(raw.bytes().position(|b| b <= b' ').unwrap_or(raw.len()));
    }
    let mut bytes = raw.bytes().enumerate();
    while let Some((i, byte)) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next();
            }
            b'>' => return Ok(i + 1),
            _ => {}
        }
    }
    Err(INVALID)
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
        edit_version: None,
        queued: false,
    })
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    fn check(body: &str, expected: &str, paths: &[&str]) {
        let mut saved = Vec::new();
        let markdown = rewrite(body, |path| {
            saved.push(path.to_owned());
            Ok(saved.len() - 1)
        })
        .unwrap();
        assert_eq!(markdown, expected);
        assert_eq!(saved, paths);
    }

    #[test]
    fn nested_report_blocks_share_image_positions_and_leave_code_alone() {
        let body = "Café ![A](a.png)

````lina:fold Details
![B](b.jpg)

~~~lina:callout note Sales
![C](c.gif)

```rust
![example](missing.png)
```
~~~
![D](d.webp)
````
![E](e.png)"
            .replace('\n', "\r\n");
        let paths = ["a.png", "b.jpg", "c.gif", "d.webp", "e.png"];
        let mut expected = body.clone();
        for (i, path) in paths.iter().enumerate() {
            expected = expected.replace(*path, &format!("images/{i}"));
        }
        check(&body, &expected, &paths);
    }

    #[test]
    fn reads_decoded_paths_and_replaces_only_the_original_destinations() {
        check(
            r#"![Sales](<charts/sales.png>) ![Map](<my map.png> "Old (map)") ![A](a\(1\).jpg "A") ![B](b(2).gif)"#,
            r#"![Sales](images/0) ![Map](images/1 "Old (map)") ![A](images/2 "A") ![B](images/3)"#,
            &["charts/sales.png", "my map.png", "a(1).jpg", "b(2).gif"],
        );
    }
}
