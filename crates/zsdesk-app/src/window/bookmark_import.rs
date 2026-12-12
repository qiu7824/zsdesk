use super::*;
use anyhow::{ensure, Context};
use std::{collections::HashMap, io::Read, path::Path};
use windows::{core::w, Win32::{
    System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
    UI::Shell::{Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST,
        FOS_FORCEFILESYSTEM, PathCreateFromUrlW, SIGDN_FILESYSPATH},
}};

pub(super) fn menu_item() -> MenuItemSpec {
    entry(zsdesk_core::i18n::text("导入 Clover HTML 收藏…"), "import-html", true, false)
}

fn choose(owner: HWND) -> anyhow::Result<Option<PathBuf>> {
    let dialog: IFileOpenDialog = unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        dialog.SetOptions(dialog.GetOptions()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("HTML"), pszSpec: w!("*.html;*.htm") }])?;
        if let Err(error) = dialog.Show(Some(owner)) {
            if error.code().0 as u32 == 0x800704c7 { return Ok(None); }
            return Err(error.into());
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let result = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(result?)))
    }
}

fn entities(text: &str) -> String {
    let mut rest = text;
    let mut output = String::new();
    while let Some((prefix, suffix)) = rest.split_once('&') {
        output.push_str(prefix);
        rest = suffix;
        let Some(end) = suffix.as_bytes().iter().take(12).position(|&b| b == b';') else {
            output.push('&');
            continue;
        };
        let name = &suffix[..end];
        let value = match name {
            "amp" => Some('&'), "quot" => Some('"'), "apos" => Some('\''), "lt" => Some('<'), "gt" => Some('>'),
            _ if name.starts_with("#x") || name.starts_with("#X") => u32::from_str_radix(&name[2..],16).ok().and_then(char::from_u32),
            _ => name.strip_prefix('#').and_then(|n| n.parse().ok()).and_then(char::from_u32),
        };
        if let Some(ch) = value { output.push(ch); rest = &suffix[end+1..]; }
        else { output.push('&'); }
    }
    output.push_str(rest);
    output
}

fn local_path(href: &str) -> Option<PathBuf> {
    let href = entities(href.trim());
    if href.contains('\0') { return None; }
    let path = if href.get(..5).is_some_and(|p|p.eq_ignore_ascii_case("file:")) {
        let input = wide(&href);
        let mut buf = vec![0u16;32768];
        let mut count = buf.len() as u32;
        unsafe { PathCreateFromUrlW(PCWSTR(input.as_ptr()), PWSTR(buf.as_mut_ptr()), &mut count, 0) }.ok()?;
        let end = buf.iter().position(|c|*c == 0)?;
        PathBuf::from(String::from_utf16(&buf[..end]).ok()?)
    } else { PathBuf::from(href) };
    path.is_absolute().then_some(path)
}

fn href_attr(mut attrs: &str) -> Option<&str> {
    while !attrs.trim_start().is_empty() {
        attrs = attrs.trim_start();
        let end = attrs.find(|c:char|c.is_ascii_whitespace() || c=='=').unwrap_or(attrs.len());
        let key = &attrs[..end];
        attrs = attrs[end..].trim_start();
        let Some(value) = attrs.strip_prefix('=') else { continue };
        let value = value.trim_start();
        let (field, tail) = if let Some(quote) = value.chars().next().filter(|c|matches!(c,'\''|'"')) {
            value[1..].split_once(quote)?
        } else { value.split_at(value.find(char::is_whitespace).unwrap_or(value.len())) };
        if key.eq_ignore_ascii_case("href") { return Some(field); }
        attrs = tail;
    }
    None
}

// Netscape bookmark exports use optional DT end tags. DL nesting defines the folder hierarchy.
fn import(session: &mut ExplorerSession, mut html: &str) -> anyhow::Result<usize> {
    let mut folders = HashMap::new();
    let mut links = std::collections::HashSet::new();
    let path_key = |p:&Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    for bookmark in &session.bookmarks {
        if bookmark.is_folder { folders.insert((bookmark.parent_id,bookmark.display_name.clone()),bookmark.id); }
        else if let Some(path)=bookmark.target.as_path(){links.insert((bookmark.parent_id,path_key(path)));}
    }
    let mut parents = vec![None];
    let mut category = None;
    let mut capture = None::<(bool, Option<PathBuf>, String)>;
    let mut added = 0usize;
    let mut entries = 0usize;
    while let Some((text, tag)) = html.split_once('<') {
        if let Some((_,_,title)) = &mut capture { title.push_str(text); }
        if let Some(comment) = tag.strip_prefix("!--") {
            html = comment.split_once("-->").context("HTML 注释未结束")?.1;
            continue;
        }
        let mut quoted = None;
        let end = tag.char_indices().find_map(|(i,ch)| {
            if Some(ch)==quoted { quoted=None; }
            else if quoted.is_none() {
                if ch=='>' { return Some(i); }
                if ch=='\'' || ch=='"' { quoted=Some(ch); }
            }
            None
        }).context("HTML 标签未结束")?;
        html = &tag[end+1..];
        let tag = tag[..end].trim();
        let (name,attrs) = tag.split_at(tag.find(char::is_whitespace).unwrap_or(tag.len()));
        let parent = *parents.last().unwrap();
        match name.to_ascii_lowercase().as_str() {
            "h3" => { category=None; capture=Some((true,None,String::new())); }
            "a" => { category=None; capture=Some((false,href_attr(attrs).and_then(local_path),String::new())); }
            "/h3" | "/a" => {
                let Some((folder,path,title)) = capture.take() else { continue };
                entries+=1;
                ensure!(entries<=20000, "收藏条目过多");
                let title = entities(title.trim());
                if folder && !title.is_empty() {
                    let id=*folders.entry((parent,title.clone())).or_insert_with(|| {
                        let id=session.take_id();
                        session.bookmarks.push(Bookmark::folder(id,title,parent)); added+=1; id
                    });
                    category=Some(id);
                } else if let Some(path)=path {
                    if !links.insert((parent,path_key(&path))) { continue; }
                    let label=if title.is_empty(){path_title(&path)}else{title};
                    let id=session.take_id();
                    session.bookmarks.push(Bookmark::link(id,label,ShellLocation::Path(path),parent));
                    added+=1;
                }
            }
            "dl" => { ensure!(parents.len()<128,"收藏分类层级过深"); parents.push(category.take().or(parent)); }
            "/dl" => { if parents.len()>1 { parents.pop(); } category=None; }
            _ => {}
        }
    }
    Ok(added)
}

impl WindowState {
    pub(super) fn import_bookmarks(&mut self) {
        let result = (|| -> anyhow::Result<Option<usize>> {
            let Some(path)=choose(self.hwnd)? else {return Ok(None)};
            ensure!(self.picker.is_none(), "请在文件管理窗口导入收藏");
            let mut html=String::new();
            std::fs::File::open(Path::new(&path))?.take(8*1024*1024+1).read_to_string(&mut html)?;
            ensure!(html.len()<=8*1024*1024,"收藏文件超过 8 MiB");
            let mut draft=self.session.clone();
            let added=import(&mut draft,&html)?;
            if added!=0 {
                self.session=draft;
                self.session.ui.show_bookmarks=true;
                self.save();
                unsafe { self.rebuild_bookmarks(); }
            }
            Ok(Some(added))
        })();
        match result {
            Ok(Some(added))=>self.show_message(zsdesk_core::tr_format!("已导入 {} 个收藏项",added)),
            Err(error)=>self.show_message(error.to_string()),
            Ok(None)=>{}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clover_import_keeps_nested_local_links_and_skips_duplicates() {
        let html=r#"<DL><DT><H3>设计</H3><DL><DT><A HREF="file:///C:/A%20B">A &amp; B</A>
            <DT><A href='\\server\share\方案'>共享</A><DT><A href='https://example.com'>网页</A></DL></DL>"#;
        let mut session=ExplorerSession::default();
        assert_eq!(import(&mut session,html).unwrap(),3);
        let folder=session.bookmarks.iter().find(|b|b.display_name=="设计").unwrap().id;
        let link=session.bookmarks.iter().find(|b|b.display_name=="A & B").unwrap();
        assert_eq!((link.parent_id,link.target.as_path()),(Some(folder),Some(Path::new(r"C:\A B"))));
        assert_eq!(import(&mut session,html).unwrap(),0);
    }
}
