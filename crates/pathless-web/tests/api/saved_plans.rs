//! Plans kept on the server: who can reach them, conflicts and limits.

use super::discord_login::{needs_login, Site};
use super::*;

const COMMANDS: [&str; 6] = ["list_plans", "save_plan", "open_plan", "rename_plan", "delete_plan", "delete_all_plans"];

fn named(name: &str) -> Value {
    let mut p = project();
    p["name"] = json!(name);
    p
}

/// Arguments that suit every command, for one plan.
fn all_args(id: &str, revision: i64) -> Value {
    json!({"id": id, "revision": revision, "name": "Taken over", "project": named("Taken over")})
}

impl Site {
    async fn save(&self, cookie: &str, name: &str) -> Value {
        let r = self.s.post("save_plan", cookie, json!({"project": named(name)})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }

    async fn list(&self, cookie: &str) -> Vec<Value> {
        let r = self.s.post("list_plans", cookie, json!({})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body["plans"].as_array().unwrap().clone()
    }

    fn set(&self, change: impl FnOnce(&mut Settings)) {
        let mut s = (*self.s.state.store.get()).clone();
        change(&mut s);
        self.s.state.store.save(s).unwrap();
    }
}

fn id(plan: &Value) -> &str {
    plan["id"].as_str().unwrap()
}

#[tokio::test]
async fn a_plan_comes_back_as_it_was_sent() {
    let site = Site::new().await;
    let ann = site.log_in("").await;
    let mut p = named("  Lake County  ");
    // Fields only the page knows, and a position that must stay exact.
    p["sites"][0]["nodeId"] = json!("heltec-v3");
    p["sites"][0]["antennaId"] = json!("user:mine");
    p["sites"][0]["lat"] = json!(41.600_000_000_000_01);
    p["sites"][1]["lon"] = json!(-87.170_123_456_789_12);
    let saved = site.s.post("save_plan", &ann, json!({"project": p})).await.body;
    assert_eq!((&saved["name"], &saved["revision"]), (&json!("Lake County"), &json!(1)));
    assert!(saved["updated"].as_str().unwrap().ends_with('Z') && saved.get("project").is_none());

    let opened = site.s.post("open_plan", &ann, json!({"id": id(&saved)})).await.body;
    p["name"] = json!("Lake County");
    assert_eq!(opened["project"], p);
    assert_eq!(opened["revision"], 1);
    assert_eq!(site.list(&ann).await, std::slice::from_ref(&saved));

    // Another browser of the same person sees it, and changes it.
    let laptop = site.log_in("").await;
    let change = json!({"id": id(&saved), "revision": 1, "project": named("Lake County 2")});
    let changed = site.s.post("save_plan", &laptop, change).await.body;
    assert_eq!((id(&changed), &changed["revision"]), (id(&saved), &json!(2)));

    let rename = json!({"id": id(&saved), "revision": 2, "name": " North \"é\" "});
    let renamed = site.s.post("rename_plan", &ann, rename).await.body;
    assert_eq!((&renamed["name"], &renamed["revision"]), (&json!("North \"é\""), &json!(3)));
    let opened = site.s.post("open_plan", &ann, json!({"id": id(&saved)})).await.body;
    assert_eq!(opened["project"], named("North \"é\""));
    assert_eq!(opened["bytes"], opened["project"].to_string().len());

    let gone = site.s.post("delete_plan", &ann, json!({"id": id(&saved), "revision": 3})).await;
    assert_eq!(gone.status, StatusCode::OK);
    assert!(site.list(&ann).await.is_empty());
}

#[tokio::test]
async fn another_users_plan_answers_like_an_unknown_one() {
    let site = Site::new().await;
    let ann = site.log_in_as("111", "Ann").await;
    let bob = site.log_in_as("222", "Bob").await;
    let (hers, his) = (site.save(&ann, "Ann's plan").await, site.save(&bob, "Bob's plan").await);
    assert_eq!((site.list(&ann).await, site.list(&bob).await), (vec![hers.clone()], vec![his.clone()]));

    // The right and a wrong revision, so that not even a conflict gives it away.
    for command in ["save_plan", "open_plan", "rename_plan", "delete_plan"] {
        for revision in [1, 7] {
            let real = site.s.post(command, &bob, all_args(id(&hers), revision)).await;
            let unknown = site.s.post(command, &bob, all_args(&"0".repeat(64), revision)).await;
            assert_eq!(real.status, StatusCode::NOT_FOUND, "{command}");
            assert_eq!((real.status, &real.body), (unknown.status, &unknown.body), "{command}");
            assert!(!real.body.to_string().contains("Ann"));
        }
    }
    // Saying whose plans to use changes nothing.
    let r = site.s.post("list_plans", &bob, json!({"userId": "111", "user_id": "111"})).await;
    assert_eq!(r.body["plans"], json!([his]));

    // Deleting all of one's plans leaves everyone else's.
    let r = site.s.post("delete_all_plans", &bob, json!({"userId": "111"})).await;
    assert_eq!((r.status, &r.body["deleted"]), (StatusCode::OK, &json!(1)));
    assert!(site.list(&bob).await.is_empty());
    assert_eq!(site.list(&ann).await, std::slice::from_ref(&hers));
    let opened = site.s.post("open_plan", &ann, json!({"id": id(&hers)})).await.body;
    assert_eq!(opened["project"], named("Ann's plan"));
}

#[tokio::test]
async fn one_browser_used_by_two_people_keeps_them_apart() {
    let site = Site::new().await;
    let ann = site.log_in_as("111", "Ann").await;
    let hers = site.save(&ann, "Ann's plan").await;
    assert_eq!(site.s.post("logout", &ann, json!({})).await.status, StatusCode::OK);
    assert!(needs_login(&site.s.post("list_plans", &ann, json!({})).await));

    // Bob logs in on the session Ann used, and again while still logged in as Bob.
    site.log_in_as("222", "Bob").await;
    let bob = site.log_in(&ann).await;
    assert!(site.list(&bob).await.is_empty());
    assert_eq!(site.s.post("open_plan", &bob, json!({"id": id(&hers)})).await.status, StatusCode::NOT_FOUND);
    // Ann's old cookie stopped working when it changed hands.
    assert!(needs_login(&site.s.post("list_plans", &ann, json!({})).await));
}

#[tokio::test]
async fn a_login_is_needed_whatever_the_policy() {
    use pathless_web::settings::LoginRequired;
    let site = Site::new().await;
    let ann = site.log_in("").await;
    let plan = site.save(&ann, "Mine").await;
    let stranger = site.s.new_session().await;
    for policy in [LoginRequired::None, LoginRequired::Compute, LoginRequired::All] {
        site.set(|s| s.login_required = policy);
        for command in COMMANDS {
            for cookie in ["", "pathless_session=made-up", &stranger] {
                let r = site.s.post(command, cookie, all_args(id(&plan), 1)).await;
                assert!(needs_login(&r), "{command} {cookie}: {}", r.body);
            }
        }
    }
    // An admin login is not a visitor's login.
    let (admin, _) = site.s.login().await;
    assert!(needs_login(&site.s.post("list_plans", &admin, json!({})).await));

    // Without Discord login there is nobody a plan could belong to.
    site.s.state.store.set_discord_secret(None).unwrap();
    for command in COMMANDS {
        let r = site.s.post(command, &ann, all_args(id(&plan), 1)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{command}");
    }
    assert_eq!(site.s.state.store.plans("111").unwrap().len(), 1);
}

#[tokio::test]
async fn blocking_keeps_the_plans_but_denies_them() {
    let site = Site::new().await;
    let ann = site.log_in("").await;
    let plan = site.save(&ann, "Mine").await;
    let (admin, csrf) = site.s.login().await;
    let token = [("x-csrf-token", csrf.as_str())];
    let block = async |blocked: bool| {
        let r = site.s.post_with("admin/block_user", &admin, &token, json!({"id": "111", "blocked": blocked})).await;
        assert_eq!(r.status, StatusCode::OK);
    };
    block(true).await;
    for command in COMMANDS {
        assert!(needs_login(&site.s.post(command, &ann, all_args(id(&plan), 1)).await), "{command}");
    }
    block(false).await;
    let ann = site.log_in(&ann).await;
    assert_eq!(site.list(&ann).await, std::slice::from_ref(&plan));

    // A block that did not go through the admin page still counts, with the login alive.
    site.s.state.store.set_blocked("111", true).unwrap();
    for command in COMMANDS {
        assert!(needs_login(&site.s.post(command, &ann, all_args(id(&plan), 1)).await), "{command}");
    }
    assert_eq!(site.s.state.store.plans("111").unwrap().len(), 1);
}

#[tokio::test]
async fn an_older_copy_never_overwrites_a_newer_one() {
    let site = Site::new().await;
    let ann = site.log_in("").await;
    let plan = site.save(&ann, "First").await;
    let newer = json!({"id": id(&plan), "revision": 1, "project": named("Newer")});
    assert_eq!(site.s.post("save_plan", &ann, newer).await.status, StatusCode::OK);

    for command in ["save_plan", "rename_plan", "delete_plan"] {
        let r = site.s.post(command, &ann, all_args(id(&plan), 1)).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{command}");
        assert!(r.error().contains("another tab"), "{}", r.error());
        assert_eq!((&r.body["conflict"]["revision"], &r.body["conflict"]["name"]), (&json!(2), &json!("Newer")));
    }
    let opened = site.s.post("open_plan", &ann, json!({"id": id(&plan)})).await.body;
    assert_eq!((&opened["project"]["name"], &opened["revision"]), (&json!("Newer"), &json!(2)));

    // Two saves of the same revision at once: exactly one wins.
    let save = |name| site.s.post("save_plan", &ann, json!({"id": id(&plan), "revision": 2, "project": named(name)}));
    let (a, b) = tokio::join!(save("A"), save("B"));
    let mut statuses = [a.status.as_u16(), b.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);

    for half in [json!({"id": id(&plan), "project": project()}), json!({"revision": 3, "project": project()})] {
        assert_eq!(site.s.post("save_plan", &ann, half).await.status, StatusCode::BAD_REQUEST);
    }
    assert_eq!(site.list(&ann).await.len(), 1);
}

#[tokio::test]
async fn limits_and_validation() {
    let site = Site::new().await;
    let ann = site.log_in("").await;
    site.set(|s| (s.max_plans_per_user, s.max_plan_kb) = (2, 4));
    let limits = site.s.post("web_config", &ann, json!({})).await.body["limits"].clone();
    assert_eq!((&limits["maxPlansPerUser"], &limits["maxPlanKb"]), (&json!(2), &json!(4)));
    let one = site.save(&ann, "One").await;
    site.save(&ann, "Two").await;
    let third = site.s.post("save_plan", &ann, json!({"project": named("Three")})).await;
    assert_eq!(third.status, StatusCode::CONFLICT);
    assert!(third.error().contains("as many saved plans") && third.body.get("conflict").is_none());
    // The limit is for each person, and does not stop changes to what is there.
    let bob = site.log_in_as("222", "Bob").await;
    site.save(&bob, "Three").await;

    let put = async |project: Value| {
        site.s.post("save_plan", &ann, json!({"id": id(&one), "revision": 1, "project": project})).await
    };
    let mut big = named("One");
    big["notes"] = json!("x".repeat(4 * 1024));
    let r = put(big).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(r.error().contains("4 KB"), "{}", r.error());
    let mut far = named("One");
    far["sites"][0]["lat"] = json!(123);
    let mut wide = named("One");
    wide["coverage"]["maxRadiusKm"] = json!(5_000);
    for bad in [json!([]), json!("x"), json!({}), far, wide, named(" "), named(&"x".repeat(201)), named("a\nb")] {
        let r = put(bad.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
        assert!(!r.error().is_empty());
    }
    for bad in ["", "  ", "a\u{0}b", &"x".repeat(201)] {
        let r = site.s.post("rename_plan", &ann, json!({"id": id(&one), "revision": 1, "name": bad})).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    assert!(site.list(&ann).await.contains(&one));
    // A plan with nothing drawn yet can be kept.
    let mut empty = named("One");
    (empty["sites"], empty["links"], empty["coverage"]["siteId"]) = (json!([]), json!([]), Value::Null);
    assert_eq!(put(empty).await.status, StatusCode::OK);

    // A form on another site can only send these types, and none is accepted.
    for kind in ["text/plain", "application/x-www-form-urlencoded", "multipart/form-data"] {
        for command in COMMANDS {
            let req = Request::post(format!("/api/{command}"))
                .header(header::CONTENT_TYPE, kind)
                .header(header::COOKIE, &ann)
                .body(Body::from(all_args(id(&one), 2).to_string()));
            assert_eq!(site.s.send(req.unwrap()).await.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{command}");
        }
    }
    assert_eq!(site.list(&ann).await.len(), 2);
}

#[tokio::test]
async fn too_many_calls_stop_one_person_only() {
    let site = Site::new().await;
    let ann = site.log_in("").await;
    let bob = site.log_in_as("222", "Bob").await;
    for _ in 0..pathless_web::saved::CALLS_PER_USER {
        site.list(&ann).await;
    }
    assert_eq!(site.s.post("list_plans", &ann, json!({})).await.status, StatusCode::TOO_MANY_REQUESTS);
    // A second browser does not start a new count.
    site.log_in_as("111", "Ann").await;
    let again = site.log_in("").await;
    assert_eq!(site.s.post("list_plans", &again, json!({})).await.status, StatusCode::TOO_MANY_REQUESTS);
    site.list(&bob).await;
}

#[tokio::test]
async fn admins_see_counts_and_sizes_only() {
    let site = Site::new().await;
    let ann = site.log_in_as("111", "Ann").await;
    let bob = site.log_in_as("222", "Bob").await;
    let sizes = [site.save(&ann, "Secret hilltop").await, site.save(&ann, "Secret valley").await];
    let bytes: u64 = sizes.iter().map(|p| p["bytes"].as_u64().unwrap()).sum();
    let plan = &sizes[0];
    site.s.post("rename_plan", &ann, json!({"id": id(plan), "revision": 1, "name": "Secret hill"})).await;
    let bytes = bytes - "top".len() as u64;

    let (admin, csrf) = site.s.login().await;
    let token = [("x-csrf-token", csrf.as_str())];
    let users = site.s.post_with("admin/users", &admin, &token, json!({})).await.body;
    let overview = site.s.post_with("admin/overview", &admin, &token, json!({})).await.body;
    let of = |id: &str| users["users"].as_array().unwrap().iter().find(|u| u["id"] == id).unwrap().clone();
    assert_eq!((&of("111")["plans"], &of("111")["planBytes"]), (&json!(2), &json!(bytes)));
    assert_eq!((&of("222")["plans"], &of("222")["planBytes"]), (&json!(0), &json!(0)));
    assert_eq!(overview["savedPlans"], json!({"plans": 2, "bytes": bytes, "users": 1}));
    for body in [&users, &overview] {
        let text = body.to_string();
        assert!(!text.contains("Secret") && !text.contains(id(plan)));
    }
    // The admin cookie and token do not open a plan, alone or next to another login.
    let both = format!("{bob}; {admin}");
    for (cookie, status) in [(&admin, StatusCode::UNAUTHORIZED), (&both, StatusCode::NOT_FOUND)] {
        let r = site.s.post_with("open_plan", cookie, &token, json!({"id": id(plan)})).await;
        assert_eq!(r.status, status);
    }
}
