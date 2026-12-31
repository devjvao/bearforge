use super::*;
use serde_json::{Value, json};

fn providers() -> Vec<Connection> {
    let gh = github();
    let mut cloud = gh.clone();
    cloud.provider = Provider::BitbucketCloud;
    cloud.installation = "https://bitbucket.org".into();
    cloud.username = "fixture@example.org".into();
    cloud.workspace = "team".into();
    let mut dc = gh.clone();
    dc.provider = Provider::BitbucketServer;
    dc.installation = "https://dc.example:8443/stash".into();
    dc.username = "fixture".into();
    vec![gh, cloud, dc]
}
fn info(c: &Connection, slug: &str, n: u64) -> (Value, String) {
    let full = format!("team/{slug}");
    let path = if c.provider == Provider::BitbucketServer {
        "scm/"
    } else {
        ""
    };
    let url = format!("{}/{path}{full}.git", c.installation);
    let row = match c.provider {
        Provider::Github => json!({"id":n,"full_name":full,"clone_url":url}),
        Provider::BitbucketCloud => {
            json!({"uuid":format!("{{00000000-0000-4000-8000-{n:012}}}"),"full_name":full,"links":{"clone":[{"name":"https","href":url.replacen("https://","https://fixture@",1)}]}})
        }
        Provider::BitbucketServer => {
            json!({"id":n,"slug":slug,"project":{"key":"TEAM"},"links":{"clone":[{"name":"http","href":url}]}})
        }
    };
    (row, url)
}
fn page(c: &Connection, values: Vec<Value>) -> String {
    match c.provider {
        Provider::Github => Value::Array(values),
        Provider::BitbucketCloud => json!({"values":values}),
        Provider::BitbucketServer => json!({"values":values,"isLastPage":true}),
    }
    .to_string()
}
#[test]
fn multipage_discovery_binds_each_https_clone_to_provider_identity() {
    for c in providers() {
        let (r1, _) = info(&c, "one", 1);
        let (r2, url) = info(&c, "two", 2);
        let next = "?affiliation=owner,collaborator,organization_member&per_page=100&page=2";
        let link = format!("<{next}>; rel=\"next\"");
        let (first, header) = match c.provider {
            Provider::Github => (json!([r1]), Some(link.as_str())),
            Provider::BitbucketCloud => (json!({"values":[r1],"next":"?pagelen=100&page=2"}), None),
            Provider::BitbucketServer => (
                json!({"values":[r1],"isLastPage":false,"nextPageStart":3}),
                None,
            ),
        };
        let io = Fixture::new(&[(&first.to_string(), header), (&page(&c, vec![r2]), None)]);
        let rows = discovery::discover(&c, &c.api_credential("fixture"), &io).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].clone_url, url);
        assert_eq!(io.seen.lock().unwrap().len(), 2);
        let (mut corrupt, _) = info(&c, "one", 1);
        if c.provider == Provider::Github {
            corrupt["clone_url"] = json!(url)
        } else {
            corrupt["links"]["clone"][0]["href"] = json!(url)
        };
        let io = Fixture::new(&[(&page(&c, vec![corrupt]), None)]);
        assert!(discovery::discover(&c, &c.api_credential("fixture"), &io).is_err());
    }
}
#[test]
fn unsafe_or_repeated_pagination_never_issues_second_authenticated_request() {
    let c = github();
    for next in [
        "https://elsewhere.test/enterprise/api/v3/user/repos?page=2",
        "/enterprise/api/v3/user/repos?affiliation=owner&per_page=100&page=2",
        "/enterprise/api/v3/other?affiliation=owner%2Ccollaborator%2Corganization_member&per_page=100&page=2",
        "/enterprise/api/v3/user/repos?affiliation=owner%2Ccollaborator%2Corganization_member&per_page=100&page=1",
        "?page=2&page=3",
    ] {
        let link = format!("<{next}>; rel=\"next\"");
        let io = Fixture::new(&[("[]", Some(&link))]);
        assert!(discovery::discover(&c, &c.api_credential("fixture"), &io).is_err());
        assert_eq!(io.seen.lock().unwrap().len(), 1);
    }
}
fn pr(c: &Connection, owner: &str, branch: &str, n: u64, target_branch: &str) -> Value {
    let full = format!("{owner}/repo");
    let target = "team/repo";
    let base = &c.installation;
    match c.provider {
        Provider::Github => {
            json!({"number":n,"title":"Ship it","state":"open","head":{"repo":{"full_name":full},"ref":branch},"base":{"repo":{"full_name":target},"ref":target_branch},"html_url":format!("{base}/{target}/pull/{n}")})
        }
        Provider::BitbucketCloud => {
            json!({"id":n,"title":"Ship it","state":"OPEN","source":{"repository":{"full_name":full},"branch":{"name":branch}},"destination":{"repository":{"full_name":target},"branch":{"name":target_branch}},"links":{"html":{"href":format!("{base}/{target}/pull-requests/{n}")}}})
        }
        Provider::BitbucketServer => {
            json!({"id":n,"title":"Ship it","state":"OPEN","fromRef":{"repository":{"project":{"key":owner},"slug":"repo"},"id":format!("refs/heads/{branch}")},"toRef":{"repository":{"project":{"key":"team"},"slug":"repo"},"id":format!("refs/heads/{target_branch}")},"links":{"self":[{"href":format!("{base}/projects/team/repos/repo/pull-requests/{n}/overview")}]}})
        }
    }
}
#[test]
fn inspect_only_open_pull_requests_from_exact_source_branch_and_repository() {
    for c in providers() {
        let (_, origin) = info(&c, "repo", 1);
        let mut closed = pr(&c, "team", "Feature/Topic", 12, "main");
        closed["state"] = json!("CLOSED");
        let p = page(
            &c,
            vec![
                pr(&c, "fork", "Feature/Topic", 12, "main"),
                pr(&c, "team", "feature/topic", 12, "main"),
                closed,
                pr(&c, "team", "Feature/Topic", 12, "main"),
            ],
        );
        let io = Fixture::new(&[(&p, None)]);
        let rows =
            pull_requests::lookup(&c, &origin, "Feature/Topic", &c.api_credential("fake"), &io)
                .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].number, 12);
        assert_eq!(rows[0].title, "Ship it");
        assert!(rows[0].url.starts_with(&c.installation));
        let mut wrong = pr(&c, "team", "Feature/Topic", 12, "main");
        let target = match c.provider {
            Provider::Github => &mut wrong["html_url"],
            Provider::BitbucketCloud => &mut wrong["links"]["html"]["href"],
            Provider::BitbucketServer => &mut wrong["links"]["self"][0]["href"],
        };
        *target = json!("https://other.example/steal");
        let io = Fixture::new(&[(&page(&c, vec![wrong]), None)]);
        assert!(
            pull_requests::lookup(&c, &origin, "Feature/Topic", &c.api_credential("fake"), &io)
                .is_err()
        );
    }
}
#[test]
fn pull_request_observations_serialize_each_provider_target_branch() {
    for c in providers() {
        let (_, origin) = info(&c, "repo", 1);
        let p = page(
            &c,
            vec![
                pr(&c, "team", "topic", 12, "main"),
                pr(&c, "team", "topic", 14, "Release/1.2"),
            ],
        );
        let io = Fixture::new(&[(&p, None)]);
        let rows =
            pull_requests::lookup(&c, &origin, "topic", &c.api_credential("fixture"), &io).unwrap();
        let json = serde_json::to_value(rows).unwrap();
        assert_eq!(json[0]["number"], 14);
        assert_eq!(json[0]["targetBranch"], "Release/1.2");
        assert_eq!(json[1]["number"], 12);
        assert_eq!(json[1]["targetBranch"], "main");
    }
}

#[test]
fn pull_request_observations_reject_invalid_target_branch() {
    for c in providers() {
        let (_, origin) = info(&c, "repo", 1);
        let (pointer, prefix) = match c.provider {
            Provider::Github => ("/base/ref", ""),
            Provider::BitbucketCloud => ("/destination/branch/name", ""),
            Provider::BitbucketServer => ("/toRef/id", "refs/heads/"),
        };
        let mut invalid = vec![Value::Null, json!(true)];
        for branch in [
            "",
            "release\nnext",
            "release\\next",
            "release candidate",
            "topic..old",
        ] {
            invalid.push(json!(format!("{prefix}{branch}")));
        }
        if c.provider == Provider::BitbucketServer {
            invalid.push(json!("refs/tags/main"));
        }
        for value in invalid {
            let mut row = pr(&c, "team", "topic", 12, "main");
            *row.pointer_mut(pointer).unwrap() = value;
            let p = page(&c, vec![row]);
            let io = Fixture::new(&[(&p, None)]);
            let error =
                pull_requests::lookup(&c, &origin, "topic", &c.api_credential("fixture"), &io)
                    .unwrap_err();
            assert_eq!(
                error,
                "The provider returned invalid pull request metadata."
            );
        }
    }
}

#[test]
fn dc_ssh_and_http_origins_match_context_and_cloud_credentials_use_separate_usernames() {
    let cs = providers();
    let dc = &cs[2];
    assert_eq!(
        dc.repository_key("ssh://git@dc.example:7999/TEAM/repo.git")
            .unwrap()
            .as_deref(),
        Some("TEAM/repo")
    );
    assert!(
        dc.repository_key("https://dc.example:8443/other/scm/TEAM/repo.git")
            .unwrap()
            .is_none()
    );
    let c = &cs[1];
    assert_eq!(
        c.api_credential("example").authorization(),
        GitCredential::basic("fixture@example.org", "example").authorization()
    );
    assert_eq!(
        c.git_credential("example").authorization(),
        GitCredential::basic("x-bitbucket-api-token-auth", "example").authorization()
    );
}

#[test]
fn github_numeric_repository_link_continues_on_original_named_endpoint() {
    let c = github();
    let first = "/enterprise/api/v3/repos/team/repo/pulls";
    let link = "</enterprise/api/v3/repositories/5432/pulls?head=team%3Afeature&state=open&per_page=100&page=2>; rel=\"next\"";
    let io = Fixture::new(&[("[]", Some(link)), ("[]", None)]);
    pull_requests::lookup(
        &c,
        "git@forge.example:team/repo.git",
        "feature",
        &c.api_credential("fixture"),
        &io,
    )
    .unwrap();
    let requests = io.seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(Url::parse(request).unwrap().path(), first);
    }
}

#[test]
fn bitbucket_cloud_rejects_truncated_or_invalid_totals_in_discovery_and_prs() {
    let c = providers().remove(1);
    let (_, origin) = info(&c, "repo", 1);
    let auth = c.api_credential("fixture");
    for body in [
        r#"{"values":[],"page":1,"pagelen":100,"size":101}"#,
        r#"{"values":[],"page":1,"pagelen":100,"size":1}"#,
        r#"{"values":[],"size":-1}"#,
        r#"{"values":[],"page":0,"pagelen":100,"size":0}"#,
        r#"{"values":[],"page":1,"pagelen":0,"size":0}"#,
    ] {
        let io = Fixture::new(&[(body, None)]);
        assert!(discovery::discover(&c, &auth, &io).is_err(), "{body}");
        let io = Fixture::new(&[(body, None)]);
        assert!(
            pull_requests::lookup(&c, &origin, "main", &auth, &io).is_err(),
            "{body}"
        );
    }
    // A later page may omit size. The earlier page's advertised total still applies.
    let first = r#"{"values":[],"size":1,"next":"?pagelen=100&page=2"}"#;
    let io = Fixture::new(&[(first, None), (r#"{"values":[]}"#, None)]);
    assert!(discovery::discover(&c, &auth, &io).is_err());
}

#[test]
fn cloud_counts_raw_rows_before_filtering_and_remembers_optional_totals() {
    let c = providers().remove(1);
    let (_, origin) = info(&c, "repo", 1);
    let first = json!({"values":[pr(&c, "other", "main", 12, "main")], "size":2,"next":"?state=OPEN&q=source.branch.name+%3D+%22main%22&pagelen=100&page=2"});
    let last = json!({"values":[pr(&c, "team", "main", 12, "main")],"page":2,"pagelen":100});
    let io = Fixture::new(&[(&first.to_string(), None), (&last.to_string(), None)]);
    let prs = pull_requests::lookup(&c, &origin, "main", &c.api_credential("test"), &io).unwrap();
    assert_eq!(prs.len(), 1);
}

#[test]
fn cloud_accepts_page_length_changes_and_an_earlier_size_outgrown_by_the_rows() {
    let c = providers().remove(1);
    let (one, _) = info(&c, "one", 1);
    let (two, _) = info(&c, "two", 2);
    let first = json!({
        "values": [one], "size": 1, "pagelen": 10, "next": "?pagelen=100&page=2"
    });
    let last = json!({"values": [two], "pagelen": 100});
    let io = Fixture::new(&[(&first.to_string(), None), (&last.to_string(), None)]);
    let rows = discovery::discover(&c, &c.api_credential("fixture"), &io).unwrap();
    assert_eq!(rows.len(), 2);
}

#[test]
fn cloud_cursor_only_continuations_retain_reviewed_pr_filters_and_page_size() {
    let c = providers().remove(1);
    let auth = c.api_credential("fixture");
    let origin = "https://bitbucket.org/team/repo.git";
    let second = page(&c, vec![pr(&c, "team", "topic", 12, "main")]);
    let first = r#"{"values":[],"next":"?page=2"}"#;
    let io = Fixture::new(&[(first, None), (&second, None)]);
    let rows = pull_requests::lookup(&c, origin, "topic", &auth, &io).unwrap();
    assert_eq!(rows.len(), 1);
    let seen = io.seen.lock().unwrap();
    let query = |address: &str| {
        Url::parse(address)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let mut expected = query(&seen[0]);
    expected.insert("page".into(), "2".into());
    assert_eq!(query(&seen[1]), expected);
    let repo = info(&c, "repo", 1).0;
    let second = page(&c, vec![repo]);
    let io = Fixture::new(&[(first, None), (&second, None)]);
    assert_eq!(discovery::discover(&c, &auth, &io).unwrap().len(), 1);
    assert_eq!(query(&io.seen.lock().unwrap()[1])["pagelen"], "100");

    for next in [
        "?page=2&state=DECLINED",
        "?page=2&q=other",
        "?page=2&sort=title",
        "?page=2&page=3",
    ] {
        let body = json!({"values":[],"next":next}).to_string();
        let io = Fixture::new(&[(&body, None)]);
        assert!(pull_requests::lookup(&c, origin, "topic", &auth, &io).is_err());
        assert_eq!(io.seen.lock().unwrap().len(), 1);
    }
}

#[test]
fn cloud_ssh_alias_matches_the_same_repository_without_expanding_grants() {
    let c = providers().remove(1);
    let key = c
        .repository_key("https://bitbucket.org/team/repo.git")
        .unwrap();
    assert!(key.is_some());
    for alias in [
        "git@ssh.bitbucket.org:team/repo.git",
        "ssh://git@ssh.bitbucket.org:22/team/repo.git",
    ] {
        assert_eq!(c.repository_key(alias).unwrap(), key);
        assert!(
            c.repository(alias).is_err(),
            "Git grants require exact HTTPS URLs"
        );
        let io = Fixture::new(&[(r#"{"values":[]}"#, None)]);
        assert!(
            pull_requests::lookup(&c, alias, "main", &c.api_credential("fixture"), &io).is_ok()
        );
        assert_eq!(io.seen.lock().unwrap().len(), 1);
    }
    for other in [
        "ssh://git@ssh.bitbucket.org:7999/team/repo.git",
        "ssh://alice@ssh.bitbucket.org/team/repo.git",
        "ssh://ssh.bitbucket.org/team/repo.git",
        "git@ssh.bitbucket.org:different/repo.git",
        "git@other.example:team/repo.git",
        "https://ssh.bitbucket.org/team/repo.git",
    ] {
        assert_eq!(c.repository_key(other).unwrap(), None, "{other}");
    }
    let dc = providers().remove(2);
    assert_eq!(
        dc.repository_key("git@ssh.bitbucket.org:team/repo.git")
            .unwrap(),
        None
    );
}

#[test]
fn cli_parity_cloud_rejects_a_contradictory_terminal_position() {
    let c = providers().remove(1);
    let auth = c.api_credential("fixture");
    let (repo, origin) = info(&c, "repo", 1);
    let responses = |row: Value| {
        let first =
            json!({"page":1,"pagelen":1,"size":2,"values":[row],"next":"?page=2"}).to_string();
        let last = json!({"page":1,"pagelen":1,"size":2,"values":[row]}).to_string();
        Fixture::new(&[(&first, None), (&last, None)])
    };
    let repos = responses(repo);
    let pulls = responses(pr(&c, "team", "main", 1, "develop"));
    let discovery = discovery::discover(&c, &auth, &repos);
    let lookup = pull_requests::lookup(&c, &origin, "main", &auth, &pulls);
    assert_eq!(repos.seen.lock().unwrap().len(), 2);
    assert_eq!(pulls.seen.lock().unwrap().len(), 2);
    assert!(
        discovery.is_err() && lookup.is_err(),
        "accepted incomplete discovery={:?}, pull requests={:?}",
        discovery.map(|v| v.len()),
        lookup.map(|v| v.len())
    );
}

#[test]
fn cli_parity_github_unknown_matching_state_is_not_an_empty_observation() {
    let c = providers().remove(0);
    let (_, origin) = info(&c, "repo", 1);
    let mut row = pr(&c, "team", "main", 1, "develop");
    row["state"] = json!("unknown");
    let body = page(&c, vec![row]);
    let io = Fixture::new(&[(&body, None)]);
    let result = pull_requests::lookup(&c, &origin, "main", &c.api_credential("fixture"), &io);
    assert!(
        result.is_err(),
        "invalid state reported as a successful result: {result:?}"
    );
}
