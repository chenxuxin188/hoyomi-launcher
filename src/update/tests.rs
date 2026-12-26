use super::*;

#[test]
fn only_the_published_file_is_put_in_place() {
    let sum = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    assert!(is_the_release(sum, Some(sum)));
    assert!(is_the_release(sum, Some(&sum.to_uppercase())));
    assert!(!is_the_release(sum, Some(&sum.replace('9', "8"))));
    // No release of that version, or none with a checksum: nothing to go by.
    assert!(!is_the_release(sum, None));
    assert!(!is_the_release("", Some("")));

    let file = std::env::temp_dir().join(format!("hoyomi-sum-{}", std::process::id()));
    std::fs::write(&file, b"test").unwrap();
    assert_eq!(sha256_of(&file).unwrap(), sum);
    // A file that is no signed list gives nothing to hold an exe against.
    assert_eq!(listed(&file, "9.9.9"), None);
    assert_eq!(listed(Path::new("Z:\\no\\such\\file"), "9.9.9"), None);
    let _ = std::fs::remove_file(&file);
}

/// Errors made the way this module makes them: the cause under what
/// was said about it on the way up.
#[test]
fn a_failed_update_is_told_by_what_the_error_is() {
    let wrapped = |e: anyhow::Error| e.context("fastly.jsdelivr.net").context("the update could not be downloaded from any of 9 places; the last");
    let declined = failure::marked(Cause::Declined, "the update needs administrator permission and the prompt was declined");
    assert_eq!(trouble_of(&declined), Some(Trouble::Declined));
    let mismatch: anyhow::Error = NotPublished("the downloaded file does not match its published checksum".into()).into();
    assert_eq!(trouble_of(&wrapped(mismatch)), Some(Trouble::NotTheRelease));
    let quiet = failure::marked(Cause::Offline, "the download server does not answer");
    assert_eq!(trouble_of(&wrapped(quiet)), Some(Trouble::Unreachable));
    // The words stay what they were, for the log and the console.
    let said = format!("{:#}", wrapped(NotPublished("the download is larger than the update is".into()).into()));
    assert_eq!(said, "the update could not be downloaded from any of 9 places; the last: fastly.jsdelivr.net: the download is larger than the update is");
    // Words alone name no trouble, and neither does a full disk.
    assert_eq!(trouble_of(&wrapped(anyhow!("the download server answered 403 Forbidden; the prompt was declined"))), None);
    assert_eq!(trouble_of(&wrapped(std::io::Error::from(std::io::ErrorKind::StorageFull).into())), None);
}

/// With a server on this PC that listens and never answers: no request
/// leaves the PC.
#[test]
fn a_place_that_does_not_answer_is_no_connection() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/manifest", silent.local_addr().unwrap().port());
    let http = reqwest::Client::builder().timeout(Duration::from_millis(300)).no_proxy().build().unwrap();
    let timed_out = rt.block_on(async { http.get(&url).send().await }).unwrap_err();
    // As `signed_list` hands on what `list_at` got.
    let error = anyhow::Error::new(timed_out).context("GitHub").context("the update list could not be had from any of 9 places; the last");
    assert_eq!(trouble_of(&error), Some(Trouble::Unreachable));
}

#[test]
fn a_declined_prompt_leaves_the_update_on_offer_and_any_other_failure_keeps_it_to_try_again() {
    let release = Release::pretend("9.9.9");
    let declined = failure::marked(Cause::Declined, "the update needs administrator permission and the prompt was declined");
    assert!(matches!(not_installed(release.clone(), &declined), State::Available(r) if r.version == "9.9.9"));
    let failed = |e: anyhow::Error| match not_installed(release.clone(), &e) {
        State::Failed(failure) => failure,
        _ => panic!("not on show as failed: {:#}", e),
    };
    let broken = failed(anyhow!("putting the update in place failed (exit code 1)").context("cannot update"));
    assert_eq!((broken.kind, broken.detail.as_str()), (None, "cannot update: putting the update in place failed (exit code 1)"));
    assert_eq!(broken.retry.map(|r| r.version).as_deref(), Some("9.9.9"));
    let other = failed(NotPublished("the downloaded file is not the one published for 9.9.9".into()).into());
    assert_eq!(other.kind, Some(Trouble::NotTheRelease));
    assert!(other.retry.is_some());
}

#[test]
fn an_update_that_was_not_put_in_place_stays_on_show_when_the_next_look_is_due() {
    let release = Release::pretend("9.9.9");
    // Found in the morning and failed in the afternoon: the look that
    // is due by then must not put "looking" in the failure's place.
    let failed = not_installed(release.clone(), &anyhow!("putting the update in place failed (exit code 1)"));
    assert!(matches!(&failed, State::Failed(Failure { retry: Some(_), .. })));
    assert!(!failed.gives_way_to_a_check());
    // Nor is anything else replaced that waits for the user, or is at work.
    assert!(!State::Available(release.clone()).gives_way_to_a_check());
    assert!(!State::Downloading(release, 0.5).gives_way_to_a_check());
    assert!(!State::Checking.gives_way_to_a_check());
    // A look that failed is tried again, as before.
    let unanswered = State::Failed(Failure { kind: Some(Trouble::Unreachable), detail: String::new(), retry: None });
    assert!(unanswered.gives_way_to_a_check());
    assert!(State::Idle.gives_way_to_a_check() && State::UpToDate.gives_way_to_a_check());
}

#[test]
fn every_trouble_has_a_sentence_in_every_language() {
    let failure = |kind, retry: bool| Failure { kind, detail: String::new(), retry: retry.then(|| Release::pretend("9.9.9")) };
    let all = [
        failure(Some(Trouble::Declined), true),
        failure(Some(Trouble::Unreachable), false),
        failure(Some(Trouble::NotTheRelease), true),
        failure(None, true),
        failure(None, false),
    ];
    for lang in Lang::ALL {
        let said: std::collections::HashSet<&str> = all.iter().map(|f| f.said(lang)).collect();
        assert_eq!(said.len(), all.len(), "{:?}: {:?}", lang, said);
        assert!(said.iter().all(|s| s.chars().count() > 4 && !s.contains('{')), "{:?}: {:?}", lang, said);
    }
    // The sentence for a kind is the same whatever was being done.
    assert_eq!(failure(Some(Trouble::Unreachable), true).said(Lang::Zh), failure(Some(Trouble::Unreachable), false).said(Lang::Zh));
    // Not left in English where the interface is not.
    for f in &all {
        assert_ne!(f.said(Lang::Ja), f.said(Lang::En));
        assert_ne!(f.said(Lang::Ko), f.said(Lang::En));
    }
}

#[test]
fn the_update_comes_from_this_project_only() {
    assert!(is_release_file("https://github.com/chenxuxin188/hoyomi-launcher/releases/download/v0.1.0/hoyomi.exe"));
    assert!(is_release_file(&exe_url("0.1.0-beta.6")));
    for other in [
        "http://github.com/chenxuxin188/hoyomi-launcher/releases/download/v0.1.0/hoyomi.exe",
        "https://github.com/somebody-else/hoyomi-launcher/releases/download/v9/hoyomi.exe",
        "https://github.com.example.org/chenxuxin188/hoyomi-launcher/releases/download/v9/hoyomi.exe",
        "https://example.org/hoyomi.exe",
        "file:///C:/hoyomi.exe",
    ] {
        assert!(!is_release_file(other), "{}", other);
    }
}

#[test]
fn github_first_then_the_mirrors() {
    let mirrors = || vec!["https://a.example/".to_string(), "https://b.example/".to_string()];
    let names = |routes: Vec<Route>| routes.iter().map(Route::name).collect::<Vec<_>>();
    assert_eq!(names(routes(None, mirrors(), None)), ["GitHub", "a.example", "b.example"]);
    // The proxy set in Windows before a direct try, and never for a mirror.
    let through = routes(Some("http://127.0.0.1:7890".into()), mirrors(), None);
    assert_eq!(names(through.clone()), ["GitHub, through the system proxy", "GitHub", "a.example", "b.example"]);
    assert!(through[1..].iter().all(|r| r.proxy.is_none()));
    // The mirror that had the list is the first asked for the exe.
    assert_eq!(names(routes(None, mirrors(), Some("https://b.example/"))), ["b.example", "GitHub", "a.example"]);
    assert_eq!(names(routes(None, mirrors(), Some("https://gone.example/"))), ["GitHub", "a.example", "b.example"]);

    let exe = exe_url("1.2.3");
    assert_eq!(through[0].url(&exe), exe);
    assert_eq!(
        through[2].url(&exe),
        "https://a.example/https://github.com/chenxuxin188/hoyomi-launcher/releases/download/v1.2.3/hoyomi.exe"
    );
}

/// The places a check asks, as `signed_list` puts them together: GitHub
/// through a proxy and directly, two mirrors, and jsDelivr.
const RAW: &str = "https://raw.githubusercontent.com/o/r/update/manifest";
const VIA_A: &str = "https://a.example/https://raw.githubusercontent.com/o/r/update/manifest";
const VIA_B: &str = "https://b.example/https://raw.githubusercontent.com/o/r/update/manifest";
const JSDELIVR_1: &str = "https://cdn.jsdelivr.net/gh/o/r@update/manifest";

fn places() -> Vec<(Route, String)> {
    let mirrors = vec!["https://a.example/".to_string(), "https://b.example/".to_string()];
    let mut all: Vec<(Route, String)> =
        routes(Some("http://127.0.0.1:7890".into()), mirrors, None).into_iter().map(|r| (r.clone(), r.url(RAW))).collect();
    all.push((Route { proxy: None, mirror: None }, JSDELIVR_1.to_string()));
    all
}

#[test]
fn the_place_that_had_the_list_is_asked_first() {
    let order = |remembered: &str| remembered_first(places(), remembered).iter().map(|(route, url)| mark(route, url)).collect::<Vec<_>>();
    let usual = [
        format!("proxy {}", RAW),
        format!("direct {}", RAW),
        format!("direct {}", VIA_A),
        format!("direct {}", VIA_B),
        format!("direct {}", JSDELIVR_1),
    ];
    assert_eq!(order(""), usual);
    // A mirror, and the others in the order they had.
    assert_eq!(order(&usual[3]), [3, 0, 1, 2, 4].map(|at| usual[at].clone()));
    // As the file holds it, with a line break.
    assert_eq!(order(&format!("{}\r\n", usual[4]))[..2], [usual[4].clone(), usual[0].clone()]);
    // GitHub directly is another place than GitHub through the proxy.
    assert_eq!(order(&usual[1])[..2], [usual[1].clone(), usual[0].clone()]);
    assert_eq!(order(&usual[0]), usual);
    // What is none of the places changes nothing: a mirror no longer
    // listed, a mirror through the proxy (none is asked so), an address
    // alone, and whatever else the file may hold.
    for unknown in [
        "direct https://gone.example/https://raw.githubusercontent.com/o/r/update/manifest".to_string(),
        format!("proxy {}", VIA_A),
        VIA_A.to_string(),
        format!("direct  {}", VIA_A),
        format!("direct {}\ndirect {}", VIA_A, VIA_B),
        "\0\u{feff}garbage".to_string(),
    ] {
        assert_eq!(order(&unknown), usual, "{:?}", unknown);
    }
}

#[test]
fn a_place_that_is_not_github_is_asked_first_for_a_few_days_only() {
    let day = Duration::from_secs(24 * 3600);
    let first = |route: &Route, url: &str, age: Option<Duration>| still_first(&mark(route, url), RAW, age);
    let all = places();
    let (proxy, direct, mirror, jsdelivr) = (&all[0], &all[1], &all[3], &all[4]);
    // A mirror, and jsDelivr: while what was written down is fresh.
    for (route, url) in [mirror, jsdelivr] {
        assert!(first(route, url, Some(Duration::ZERO)), "{}", url);
        assert!(first(route, url, Some(day * 2)), "{}", url);
        assert!(first(route, url, Some(REMEMBERED_FOR)), "{}", url);
        // Then the usual order, GitHub first, for one check.
        assert!(!first(route, url, Some(REMEMBERED_FOR + Duration::from_secs(1))), "{}", url);
        assert!(!first(route, url, Some(day * 400)), "{}", url);
        // A time that cannot be told, or one yet to come.
        assert!(!first(route, url, None), "{}", url);
    }
    // GitHub itself, either way to it, without limit.
    for (route, url) in [proxy, direct] {
        for age in [Some(Duration::ZERO), Some(day * 400), None] {
            assert!(first(route, url, age), "{:?} {:?}", route, age);
        }
    }
    // As the file holds it, with a line break.
    assert!(still_first(&format!("direct {}\r\n", RAW), RAW, None));
    // Whatever else the file may hold is not kept past its time
    // either (and is none of the places anyway).
    assert!(!still_first("\0\u{feff}garbage", RAW, Some(day * 4)));
    assert!(!still_first(RAW, RAW, None), "an address alone is no place");

    // The time is the file's: of now once written, none where the
    // clock has been set back since or there is no file.
    let file = std::env::temp_dir().join(format!("hoyomi-route-{}", std::process::id()));
    let _ = std::fs::remove_file(&file);
    assert_eq!(written_ago(&file), None);
    keep(&file, mark(&mirror.0, &mirror.1).as_bytes());
    assert!(written_ago(&file).is_some_and(|age| age < day));
    let set = |to: std::time::SystemTime| std::fs::File::options().write(true).open(&file).unwrap().set_modified(to).unwrap();
    set(std::time::SystemTime::now() - day * 4);
    assert!(written_ago(&file).is_some_and(|age| age > REMEMBERED_FOR && age < day * 5));
    // Written anew, as after a check in the usual order, the days
    // are counted from now, though it is the same place.
    keep(&file, mark(&mirror.0, &mirror.1).as_bytes());
    assert!(written_ago(&file).is_some_and(|age| age < day));
    set(std::time::SystemTime::now() + day);
    assert_eq!(written_ago(&file), None);
    let _ = std::fs::remove_file(&file);
}

/// What a place answers in a test: a list made at that time, or 404.
/// One that is not named does not answer.
#[derive(Clone, Copy)]
enum Answer {
    List(i64),
    NotThere,
}

/// `first_list` over `places()` with a list of time `kept` kept from
/// before: what it came to, and the addresses asked, in order.
fn ask_all(kept: Option<i64>, answers: &[(&str, Answer)]) -> (Result<Had>, Vec<String>) {
    let list = |made: i64| (Manifest { generated: made, ..Default::default() }, format!("list of {}", made).into_bytes());
    let kept = kept.map(list);
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = |_: Route, url: String| {
        let answer = answers.iter().find(|(at, _)| *at == url).map(|(_, answer)| *answer);
        asked.borrow_mut().push(url);
        async move {
            match answer {
                Some(Answer::List(made)) => Ok(list(made)),
                Some(Answer::NotThere) => Err(NotThere.into()),
                None => Err(anyhow!("does not answer")),
            }
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let had = rt.block_on(first_list(places(), kept.as_ref(), RAW, ask));
    (had, asked.into_inner())
}

#[test]
fn the_first_place_that_has_the_list_is_the_last_asked() {
    let (had, asked) = ask_all(None, &[(VIA_A, Answer::List(100)), (VIA_B, Answer::List(200))]);
    let had = had.unwrap();
    assert_eq!((had.list.generated, had.url.as_deref(), had.route.mirror.as_deref()), (100, Some(VIA_A), Some("https://a.example/")));
    assert_eq!(asked, [RAW, RAW, VIA_A]);
    // Nobody answers: that is said, with how many were asked.
    let (had, asked) = ask_all(Some(100), &[]);
    let failed = format!("{:#}", had.err().unwrap());
    assert!(failed.contains("any of 5 places") && failed.contains("does not answer"), "{}", failed);
    assert_eq!(asked.len(), 5);
    // GitHub itself has no list: no mirror is asked for one. A mirror
    // that has none says nothing about the others.
    let (had, asked) = ask_all(None, &[(RAW, Answer::NotThere), (VIA_A, Answer::List(100))]);
    assert!(format!("{:#}", had.err().unwrap()).contains("no update list has been published yet"));
    assert_eq!(asked, [RAW]);
    let (had, asked) = ask_all(None, &[(VIA_A, Answer::NotThere), (VIA_B, Answer::List(100))]);
    assert_eq!(had.unwrap().url.as_deref(), Some(VIA_B));
    assert_eq!(asked, [RAW, RAW, VIA_A, VIA_B]);
}

#[test]
fn a_list_older_than_the_one_kept_is_not_taken() {
    // The first mirror hands out a copy from before: the next is asked.
    let (had, asked) = ask_all(Some(200), &[(VIA_A, Answer::List(100)), (VIA_B, Answer::List(200))]);
    let had = had.unwrap();
    assert_eq!((had.list.generated, had.url.as_deref()), (200, Some(VIA_B)));
    assert_eq!(asked, [RAW, RAW, VIA_A, VIA_B]);
    // A newer one is what a check is for.
    let (had, _) = ask_all(Some(200), &[(VIA_A, Answer::List(300))]);
    let had = had.unwrap();
    assert_eq!((had.list.generated, had.file, had.url.as_deref()), (300, b"list of 300".to_vec(), Some(VIA_A)));
    // Only older ones to be had: the kept one is the answer, no place
    // is remembered for it, and the exe is asked for where an answer
    // came from.
    let (had, asked) = ask_all(Some(200), &[(VIA_B, Answer::List(100)), (JSDELIVR_1, Answer::List(150))]);
    let had = had.unwrap();
    assert_eq!((had.list.generated, had.file, had.url), (200, b"list of 200".to_vec(), None));
    assert_eq!(had.route.mirror.as_deref(), Some("https://b.example/"));
    assert_eq!(asked.len(), 5);
    // With nothing kept there is nothing to be older than.
    let (had, _) = ask_all(None, &[(VIA_A, Answer::List(-5))]);
    assert_eq!(had.unwrap().url.as_deref(), Some(VIA_A));
}

/// Not run with the others: it asks a server on the internet, one of
/// Microsoft's for Windows itself. The certificate authority that
/// vouches for it is in the store of every Windows, the PC's own, and
/// not among those built in: a run with administrator rights trusts
/// it as every other does. `HOYOMI_TEST_HTTPS` names another server to
/// ask: one with a certificate of a throwaway authority that was put
/// in the store of the user alone, which is what such a run is not to
/// go by.
#[test]
#[ignore = "asks a server on the internet"]
fn what_only_windows_vouches_for_is_trusted_and_with_administrator_rights_what_the_pc_vouches_for() {
    let own = std::env::var("HOYOMI_TEST_HTTPS").ok();
    let url = own.clone().unwrap_or_else(|| "https://settings-win.data.microsoft.com/".into());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    // Whatever the server answers: that it is talked to at all is the point.
    let asked = |http: reqwest::Client| rt.block_on(async { http.get(&url).timeout(Duration::from_secs(20)).send().await }).map(|resp| resp.status());
    let games = asked(api::Api::new().unwrap().http().clone());
    assert!(games.is_ok(), "{:?}", games);
    let github = Route { proxy: None, mirror: None };
    let update = asked(github.client_of(false).unwrap());
    assert!(update.is_ok(), "{:?}", update);
    let with_rights = asked(github.client_of(true).unwrap());
    match own {
        // Vouched for by the PC's own store.
        None => assert!(with_rights.is_ok(), "{:?}", with_rights),
        // Vouched for by what the user's store alone holds.
        Some(_) => {
            let refused = format!("{:?}", with_rights.unwrap_err());
            assert!(refused.contains("UnknownIssuer"), "{}", refused);
        }
    }
}

#[test]
fn the_proxy_windows_is_set_to() {
    let of = |s: &str| proxy_from_setting(s);
    assert_eq!(of("127.0.0.1:7890").as_deref(), Some("http://127.0.0.1:7890"));
    assert_eq!(of("http://127.0.0.1:7890").as_deref(), Some("http://127.0.0.1:7890"));
    assert_eq!(of("http=127.0.0.1:7890;https=127.0.0.1:7891;ftp=x:1").as_deref(), Some("http://127.0.0.1:7891"));
    assert_eq!(of("http=proxy.corp:8080").as_deref(), Some("http://proxy.corp:8080"));
    assert_eq!(of("[::1]:7890").as_deref(), Some("http://[::1]:7890"));
    // Nothing a request for HTTPS could go through, or nothing at all.
    assert_eq!(of("socks=127.0.0.1:1080"), None);
    assert_eq!(of("socks5://127.0.0.1:1080"), None);
    assert_eq!(of(""), None);
    assert_eq!(of("not a proxy"), None);
}

/// A launcher that starts cleans up beside its exe, and a second download of
/// the same update writes to the same file: neither may touch one under way.
#[cfg(windows)]
#[test]
fn a_download_under_way_is_nobody_elses_to_delete_or_write_to() {
    let dir = std::env::temp_dir().join(format!("hoyomi-under-way-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let to = dir.join("hoyomi.exe.new");
    let mut file = create(&to).unwrap();
    file.write_all(b"half of").unwrap();
    assert!(std::fs::remove_file(&to).is_err());
    assert!(create(&to).is_err() && std::fs::File::create(&to).is_err());
    file.write_all(b" the update").unwrap();
    file.sync_all().unwrap();
    drop(file);
    assert_eq!(std::fs::read(&to).unwrap(), b"half of the update");
    // Over, it is a file as any other.
    assert!(create(&to).is_ok());
    std::fs::remove_file(&to).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
