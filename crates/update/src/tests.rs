use super::*;

const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn release(tag: &str, more: &str, files: &str) -> String {
    format!(r#"{{ "tag_name": "{tag}", "name": "x", {more} "assets": [{files}] }}"#)
}

fn file(name: &str, address: &str) -> String {
    format!(
        r#"{{ "name": "{name}", "size": 3, "digest": "sha256:{HASH}", "browser_download_url": "{address}" }}"#
    )
}

fn found(releases: &[String]) -> Option<Release> {
    newest(format!("[{}]", releases.join(",")).as_bytes()).unwrap()
}

#[test]
fn versions_are_compared_as_numbers() {
    let version = |text| Version::read(text).unwrap();
    assert!(version("0.10.0") > version("0.9.12"));
    assert!(version("1.0.0") > version("0.99.99"));
    assert_eq!(version("0.2.0").to_string(), "0.2.0");
    for text in ["", "1.2", "1.2.3.4", "0.2.0-test", "+1.2.3", "1..2", "1.2.x", "99999999999.0.0"] {
        assert_eq!(Version::read(text), None, "{text}");
    }
    assert_ne!(Version::own(), Version([0; 3]));
}

#[test]
fn the_newest_release_counts() {
    assert_eq!(found(&[]), None);
    let address = "https://example.com/setup.exe";
    let setup = |version: &str| file(&format!("files-explorer-{version}-setup.exe"), address);
    let all = [
        release("v0.9.0", "", &setup("0.9.0")),
        release("v0.10.0", r#""prerelease": true,"#, &[file("notes.txt", ""), setup("0.10.0")].join(",")),
        release("v0.11.0", r#""draft": true,"#, &setup("0.11.0")),
        release("v0.12.0-test", "", &setup("0.12.0")),
        release("0.13.0", "", &setup("0.13.0")),
    ];
    let newest = found(&all).unwrap();
    assert_eq!(newest.version, Version([0, 10, 0]));
    let setup = newest.setup.unwrap();
    assert_eq!((setup.size, setup.address.as_str()), (3, address));
    assert_eq!(setup.sha256[..3], [0xba, 0x78, 0x16]);
}

#[test]
fn an_installer_without_a_hash_is_not_used() {
    let name = "files-explorer-0.2.0-setup.exe";
    let right = file(name, "https://example.com/");
    let wrong = [
        right.replace("sha256", "md5"),
        right.replace("ba78", "ba7"),
        right.replace("ba78", "bäx"),
        right.replace("digest", "x"),
        right.replace(": 3", ": 999999999999"),
        right.replace("0.2.0", "0.1.0"),
    ];
    assert!(found(&[release("v0.2.0", "", &right)]).unwrap().setup.is_some());
    for file in wrong {
        assert_eq!(found(&[release("v0.2.0", "", &file)]).unwrap().setup, None, "{file}");
    }
}

#[test]
fn nonsense_is_an_error() {
    for list in ["", "<html>", r#"{ "message": "Not Found" }"#] {
        assert!(newest(list.as_bytes()).is_err());
    }
    assert_eq!(newest(br#"[1, {}, { "tag_name": 3 }]"#).unwrap(), None);
}

#[test]
fn addresses_are_taken_apart() {
    let github = Address { secure: true, host: "github.com", port: 443, path: "/a?b=c" };
    assert_eq!(Address::read("https://github.com/a?b=c").unwrap(), github);
    assert_eq!(Address::read("http://localhost:81/").unwrap().port, 81);
    for wrong in ["", "github.com/a", "ftp://github.com/a", "https://github.com", "https://a:b/"] {
        assert!(Address::read(wrong).is_err(), "{wrong}");
    }
}

#[cfg(windows)]
mod online {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// Answers so many questions with what belongs to their path. The parts in
    /// curly brackets get the server's own address.
    fn serve(pages: Vec<(&'static str, u16, String)>, questions: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let own = format!("http://{}", listener.local_addr().unwrap());
        let address = own.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(questions) {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map(Result::unwrap);
                let first = lines.next().unwrap();
                let asked: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
                assert!(
                    asked.iter().any(|line| line.starts_with("User-Agent: files-explorer/")),
                    "{asked:?}"
                );
                let path = first.split(' ').nth(1).unwrap();
                let (_, status, text) = pages.iter().find(|page| page.0 == path).unwrap();
                let text = text.replace("{own}", &own);
                let to = if *status == 302 { format!("Location: {text}\r\n") } else { String::new() };
                let length = text.len();
                write!(
                    stream,
                    "HTTP/1.1 {status} x\r\nContent-Length: {length}\r\n{to}Connection: close\r\n\r\n{text}"
                )
                .unwrap();
            }
        });
        address
    }

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("fx update {name} {}", std::process::id()))
    }

    #[test]
    fn a_release_is_found_and_fetched() {
        let files = file("files-explorer-0.2.0-setup.exe", "{own}/setup");
        let pages = vec![
            ("/list", 200, format!("[{}]", release("v0.2.0", "", &files))),
            ("/setup", 302, "{own}/moved".into()),
            ("/moved", 200, "abc".into()),
        ];
        let server = serve(pages, 3);
        let release = look_at(&format!("{server}/list")).unwrap().unwrap();
        let folder = folder("found");
        let mut seen = 0;
        let ready = fetch(&release, &folder, |bytes| seen = bytes).unwrap();
        assert_eq!((seen, std::fs::read(&ready.path).unwrap()), (3, b"abc".to_vec()));
        // Nobody can put something else in its place.
        assert!(std::fs::write(&ready.path, "other").is_err());
        assert!(std::fs::remove_file(&ready.path).is_err());
        clear(&folder);
        assert!(ready.path.exists());
        drop(ready);
        clear(&folder);
        assert!(!folder.exists());
    }

    #[test]
    fn another_file_is_not_accepted() {
        let files = file("files-explorer-0.2.0-setup.exe", "{own}/setup");
        for (text, why) in [("abd", "is not the installer"), ("abcd", "more than it should"), ("", "is not")]
        {
            let list = format!("[{}]", release("v0.2.0", "", &files));
            let server = serve(vec![("/list", 200, list), ("/setup", 200, text.into())], 2);
            let release = look_at(&format!("{server}/list")).unwrap().unwrap();
            let folder = folder("another");
            let error = fetch(&release, &folder, |_| {}).unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
            clear(&folder);
        }
    }

    #[test]
    fn problems_are_told_in_words() {
        let server = serve(vec![("/a", 404, String::new()), ("/b", 403, String::new())], 2);
        let why = |address: &str| look_at(address).unwrap_err().to_string();
        assert_eq!(why(&format!("{server}/a")), "GitHub answered with error 404.");
        assert!(why(&format!("{server}/b")).contains("too many"));
        assert_eq!(why("http://127.0.0.1:1/"), "GitHub cannot be reached.");
    }

    #[test]
    #[ignore = "needs GitHub"]
    fn github_answers() {
        match look() {
            Ok(newer) => println!("newer: {newer:?}"),
            // The machines of GitHub share addresses, so others may have used up the questions.
            Err(e) if e.to_string().contains("too many questions") => println!("{e}"),
            Err(e) => panic!("{e}"),
        }
        // From one server to another, as with the files of a release.
        let address = concat!(env!("CARGO_PKG_REPOSITORY"), "/raw/HEAD/LICENSE");
        let mut text = Vec::new();
        system::get(&Address::read(address).unwrap(), 1 << 20, |piece| text.write_all(piece)).unwrap();
        assert!(text.starts_with(b"MIT License"), "{}", String::from_utf8_lossy(&text));
    }
}
