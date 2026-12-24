/// Parse a standard Unix `ar` archive (`libemnapi.a`) and return `(member_name, bytes)` pairs,
/// skipping symbol tables and the GNU long-filename table.
pub(super) fn parse_ar_archive(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
  const MAGIC: &[u8] = b"!<arch>\n";
  if data.len() < MAGIC.len() || &data[..MAGIC.len()] != MAGIC {
    return Err("invalid ar archive header".to_string());
  }

  let mut members = Vec::new();
  let mut gnu_long_names: Option<&[u8]> = None;
  let mut offset = MAGIC.len();

  while offset + 60 <= data.len() {
    let header = &data[offset..offset + 60];
    if &header[58..60] != b"`\n" {
      return Err(format!("corrupt ar member header at byte offset {offset}"));
    }
    let raw_name = std::str::from_utf8(&header[0..16])
      .map_err(|e| format!("non-UTF-8 ar member name at {offset}: {e}"))?
      .trim_end();
    let size_str = std::str::from_utf8(&header[48..58])
      .map_err(|e| format!("non-UTF-8 ar member size at {offset}: {e}"))?
      .trim();
    let size: usize = size_str
      .parse()
      .map_err(|e| format!("invalid ar member size {size_str:?} at {offset}: {e}"))?;

    offset += 60;
    if offset + size > data.len() {
      return Err(format!("truncated ar member {raw_name:?} at {offset}"));
    }
    let mut body = &data[offset..offset + size];
    offset += size;
    if offset % 2 == 1 && offset < data.len() {
      offset += 1;
    }

    if raw_name == "//" {
      gnu_long_names = Some(body);
      continue;
    }
    if raw_name == "/" || raw_name == "/SYM64/" {
      continue;
    }

    let name = if let Some(rest) = raw_name.strip_prefix('/') {
      let name_offset: usize = rest
        .parse()
        .map_err(|e| format!("invalid GNU long name offset {raw_name:?}: {e}"))?;
      let table =
        gnu_long_names.ok_or_else(|| format!("GNU long name {raw_name:?} without // table"))?;
      let slice = table
        .get(name_offset..)
        .ok_or_else(|| format!("GNU long name offset {name_offset} out of bounds"))?;
      let end = slice
        .iter()
        .position(|&b| b == b'/' || b == b'\n' || b == 0)
        .unwrap_or(slice.len());
      std::str::from_utf8(&slice[..end])
        .map_err(|e| format!("non-UTF-8 GNU long name: {e}"))?
        .to_string()
    } else if let Some(rest) = raw_name.strip_prefix("#1/") {
      let name_len: usize = rest
        .parse()
        .map_err(|e| format!("invalid BSD long name length {raw_name:?}: {e}"))?;
      if name_len > body.len() {
        return Err(format!(
          "BSD long name length {name_len} exceeds member size"
        ));
      }
      let name_bytes = &body[..name_len];
      body = &body[name_len..];
      let end = name_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(name_bytes.len());
      std::str::from_utf8(&name_bytes[..end])
        .map_err(|e| format!("non-UTF-8 BSD long name: {e}"))?
        .to_string()
    } else {
      raw_name.trim_end_matches('/').to_string()
    };
    // BSD symbol table, short (`__.SYMDEF`) or long (`#1/20` + `__.SYMDEF SORTED`) form.
    if name.starts_with("__.SYMDEF") {
      continue;
    }

    members.push((name, body.to_vec()));
  }

  Ok(members)
}

#[cfg(test)]
mod tests {
  use super::super::SINGLE_THREAD_STUB_MEMBERS;
  use super::*;

  fn build_ar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, body) in entries {
      let mut header = [b' '; 60];
      let name_bytes = name.as_bytes();
      header[..name_bytes.len()].copy_from_slice(name_bytes);
      let size_str = body.len().to_string();
      header[48..48 + size_str.len()].copy_from_slice(size_str.as_bytes());
      header[58..60].copy_from_slice(b"`\n");
      out.extend_from_slice(&header);
      out.extend_from_slice(body);
      if body.len() % 2 == 1 {
        out.push(b'\n');
      }
    }
    out
  }

  #[test]
  fn parses_ar_with_gnu_long_names_and_skips_stubs() {
    let long_table = b"async_cleanup_hook.c.o/\nthreadsafe_function.c.o/\n";
    let archive = build_ar(&[
      ("/", b"\x00\x00\x00\x00"),
      ("//", long_table),
      ("node_api.c.o/", b"OBJ1"),
      ("async_work.c.o/", b"STUB1"),
      ("/0", b"OBJ2!"),
      ("/24", b"STUB2"),
    ]);

    let members = parse_ar_archive(&archive).unwrap();
    let names: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
      names,
      vec![
        "node_api.c.o",
        "async_work.c.o",
        "async_cleanup_hook.c.o",
        "threadsafe_function.c.o",
      ]
    );
    assert_eq!(members[2].1, b"OBJ2!");

    let filtered: Vec<&str> = names
      .into_iter()
      .filter(|name| !SINGLE_THREAD_STUB_MEMBERS.contains(name))
      .collect();
    assert_eq!(filtered, vec!["node_api.c.o", "async_cleanup_hook.c.o"]);
  }

  #[test]
  fn skips_bsd_long_name_symbol_table() {
    let mut symdef = b"__.SYMDEF SORTED\0\0\0\0".to_vec();
    symdef.extend_from_slice(b"TABLE");
    let archive = build_ar(&[("#1/20", &symdef), ("node_api.c.o/", b"OBJ1")]);
    let members = parse_ar_archive(&archive).unwrap();
    let names: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["node_api.c.o"]);
  }
}
