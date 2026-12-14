use super::*;
use reqwest::{Method, RequestBuilder};

impl App {
    fn household(&self, user: &Value, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}/household{path}", self.base))
            .bearer_auth(access(user))
    }

    async fn create_family(&self, user: &Value) -> anyhow::Result<Value> {
        Ok(self
            .household(user, Method::POST, "")
            .json(&json!({"name":"Family","member_name":"Alex"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn invitation(&self, user: &Value, family: &Value, role: &str) -> anyhow::Result<Value> {
        Ok(self
            .household(
                user,
                Method::POST,
                &format!("/{}/invitations", member(family)),
            )
            .json(&json!({"role":role}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    fn join_family(&self, user: &Value, invitation: &Value) -> RequestBuilder {
        self.household(user, Method::POST, "/join")
            .json(&json!({"code":invitation["code"],"member_name":"Sam"}))
    }
}

fn member(household: &Value) -> &str {
    household["membership_id"].as_str().unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn only_adults_can_rename_their_household_without_changing_the_planner() -> anyhow::Result<()>
{
    let app = App::start().await?;
    let adult = app.session("adult").await?;
    let child = app.session("child").await?;
    let family = app.create_family(&adult).await?;
    let invitation = app.invitation(&adult, &family, "child").await?;
    let joined: Value = app
        .join_family(&child, &invitation)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let rename = |user: &Value, home: &Value, name: &str| {
        app.household(user, Method::PUT, &format!("/{}/name", member(home)))
            .json(&json!({"expected_name":"Family","name":name}))
    };
    assert_eq!(
        rename(&child, &joined, "New").send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        rename(&adult, &joined, "New").send().await?.status(),
        StatusCode::FORBIDDEN
    );
    for invalid in ["   ", "a\nb", &"å".repeat(101)] {
        assert_eq!(
            rename(&adult, &family, invalid).send().await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    let path = format!("/{}/planner", member(&family));
    let before: Value = app
        .household(&adult, Method::PUT, &path)
        .json(&json!({"expected_revision":0,"planner":{"tasks":["Milk"]}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let updated: Value = rename(&adult, &family, "  Vårt hem  ")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(updated["name"], "Vårt hem");
    assert_eq!(updated["id"], family["id"]);
    assert_eq!(updated["members"], joined["members"]);
    rename(&adult, &family, "Vårt hem")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        rename(&adult, &family, "Stale edit").send().await?.status(),
        StatusCode::CONFLICT
    );
    let read: Value = app
        .household(&child, Method::GET, "")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(read["name"], "Vårt hem");
    let after: Value = app
        .household(&adult, Method::GET, &path)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(after, before);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn sharing_only_opens_the_planner_and_revocation_fences_old_devices() -> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("alice").await?;
    let child = app.session("bob").await?;
    let outsider = app.session("unrelated").await?;
    app.note(&adult).await?;
    let family = app.create_family(&adult).await?;
    let invitation = app.invitation(&adult, &family, "child").await?;
    let joined: Value = app
        .join_family(&child, &invitation)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(joined["id"], family["id"]);
    assert_eq!(joined["members"][1]["role"], "child");
    assert_eq!(
        app.items(&child).await?.json::<Value>().await?["items"],
        json!([])
    );
    let parent_path = format!("/{}/planner", member(&family));
    let child_path = format!("/{}/planner", member(&joined));
    let edit = json!({"expected_revision":0,"planner":{"tasks":["Milk"]}});
    let saved: Value = app
        .household(&child, Method::PUT, &child_path)
        .json(&edit)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(saved["revision"], 1);
    let read = app
        .household(&adult, Method::GET, &parent_path)
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(read["planner"], edit["planner"]);
    assert_eq!(
        app.household(&adult, Method::PUT, &parent_path)
            .json(&edit)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    app.create_family(&outsider).await?;
    assert_eq!(
        app.household(&outsider, Method::GET, &child_path)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.household(
            &child,
            Method::POST,
            &format!("/{}/invitations", member(&joined))
        )
        .json(&json!({"role":"adult"}))
        .send()
        .await?
        .status(),
        StatusCode::FORBIDDEN
    );
    let revoke = format!("/{}/members/{}", member(&family), member(&joined));
    assert_eq!(
        app.household(&child, Method::DELETE, &revoke)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    app.household(&adult, Method::DELETE, &revoke)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        app.household(&child, Method::GET, &child_path)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let new_invite = app.invitation(&adult, &family, "child").await?;
    let rejoined: Value = app
        .join_family(&child, &new_invite)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_ne!(member(&joined), member(&rejoined));
    assert_eq!(
        app.household(&child, Method::PUT, &child_path)
            .json(&edit)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn concurrent_redemption_is_single_use_and_members_cannot_join_twice() -> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("alice").await?;
    let first = app.session("bob").await?;
    let second = app.session("cam").await?;
    let family = app.create_family(&adult).await?;
    let invitation = app.invitation(&adult, &family, "adult").await?;
    assert_eq!(
        app.join_family(&adult, &invitation).send().await?.status(),
        StatusCode::CONFLICT
    );
    let (a, b) = tokio::try_join!(
        app.join_family(&first, &invitation).send(),
        app.join_family(&second, &invitation).send()
    )?;
    let mut statuses = [a.status(), b.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::FORBIDDEN]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn expired_and_cancelled_invitations_cannot_be_accepted() -> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("alice").await?;
    let other = app.session("bob").await?;
    let family = app.create_family(&adult).await?;
    let invitation = app.invitation(&adult, &family, "child").await?;
    sqlx::query("UPDATE household_invitations SET expires_at = now()")
        .execute(&app.pool)
        .await?;
    assert_eq!(
        app.join_family(&other, &invitation).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    let pending = app.invitation(&adult, &family, "adult").await?;
    let path = format!(
        "/{}/invitations/{}",
        member(&family),
        pending["id"].as_str().unwrap()
    );
    app.household(&adult, Method::DELETE, &path)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        app.join_family(&other, &pending).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn deletion_preserves_other_members_and_requires_an_adult_for_children() -> anyhow::Result<()>
{
    let app = App::start().await?;
    let alice = app.session("alice").await?;
    let bob = app.session("bob").await?;
    let cam = app.session("cam").await?;
    let family = app.create_family(&alice).await?;
    let child = app.invitation(&alice, &family, "child").await?;
    app.join_family(&bob, &child)
        .send()
        .await?
        .error_for_status()?;
    let delete = |code: &str| {
        app.client
            .delete(format!("{}/account", app.base))
            .bearer_auth(access(&alice))
            .json(&json!({"authorization_code":code}))
            .send()
    };
    assert_eq!(delete("unavailable").await?.status(), StatusCode::CONFLICT);
    let adult = app.invitation(&alice, &family, "adult").await?;
    let joined: Value = app
        .join_family(&cam, &adult)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    app.invitation(&cam, &joined, "child").await?;
    assert_eq!(delete("alice").await?.status(), StatusCode::ACCEPTED);
    assert!(lifecycle::purge_one(&app.pool, &app.storage).await?);
    let remaining: Value = app
        .household(&cam, Method::GET, "")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(remaining["id"], family["id"]);
    assert!(
        !remaining["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == family["membership_id"])
    );
    Ok(())
}

impl App {
    fn device(&self, path: &str) -> RequestBuilder {
        self.client.post(format!("{}/device/{path}", self.base))
    }

    fn approve(&self, adult: &Value, family: &Value, challenge: &Value) -> RequestBuilder {
        self.household(
            adult,
            Method::POST,
            &format!("/{}/pairings", member(family)),
        )
        .json(&json!({"code":challenge["code"],"child_name":"Sam"}))
    }

    fn preview(&self, challenge: &Value) -> RequestBuilder {
        self.device("approval")
            .json(&json!({"device_secret":challenge["device_secret"]}))
    }

    fn claim(&self, challenge: &Value, approval: &Value) -> RequestBuilder {
        self.device("claim")
            .json(&json!({"device_secret":challenge["device_secret"],"approval_id":approval["id"]}))
    }

    fn rotate(&self, session: &Value) -> RequestBuilder {
        self.client
            .post(format!("{}/auth/refresh", self.base))
            .json(&json!({"refresh_token":session["refresh_token"]}))
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn paired_child_can_only_sync_its_own_household_until_revoked() -> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("alex").await?;
    let family = app.create_family(&adult).await?;
    let challenge = app.device("pairing").send().await?.error_for_status()?;
    assert_eq!(challenge.headers()["cache-control"], "no-store");
    let challenge: Value = challenge.json().await?;
    assert_eq!(
        app.preview(&challenge).send().await?.status(),
        StatusCode::NO_CONTENT
    );
    app.approve(&adult, &family, &challenge)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        app.approve(&adult, &family, &challenge)
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let approval: Value = app
        .preview(&challenge)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(approval["household_name"], "Family");
    assert_eq!(approval["child_name"], "Sam");
    let wrong = json!({"device_secret":challenge["code"]});
    assert_eq!(
        app.claim(&wrong, &approval).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    let (a, b) = tokio::try_join!(
        app.claim(&challenge, &approval).send(),
        app.claim(&challenge, &approval).send()
    )?;
    let (winner, loser) = if a.status() == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(loser.status(), StatusCode::FORBIDDEN);
    let session: Value = winner.error_for_status()?.json().await?;
    let lookup = |s: &Value| {
        app.client
            .get(format!("{}/device/household", app.base))
            .bearer_auth(access(s))
    };
    let child: Value = lookup(&session)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(child["id"], family["id"]);
    assert_eq!(child["membership_id"], session["user_id"]);
    assert_eq!(child["invitations"], json!([]));
    assert!(
        child["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == session["user_id"] && m["role"] == "child" && m["name"] == "Sam")
    );
    assert_eq!(
        app.items(&session).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.approve(&session, &child, &challenge)
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.household(&session, Method::POST, "")
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.client
            .delete(format!("{}/account", app.base))
            .bearer_auth(access(&session))
            .send()
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let write = |id: &str| {
        app.client
            .put(format!("{}/device/household/{id}/planner", app.base))
            .bearer_auth(access(&session))
            .json(&json!({"expected_revision":0,"planner":{"tasks":["Milk"]}}))
    };
    assert_eq!(
        write(member(&family)).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    write(member(&child)).send().await?.error_for_status()?;
    assert_eq!(
        write(member(&child)).send().await?.status(),
        StatusCode::CONFLICT
    );
    let read: Value = app
        .household(
            &adult,
            Method::GET,
            &format!("/{}/planner", member(&family)),
        )
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(read["planner"]["tasks"][0], "Milk");
    let fresh: Value = app
        .rotate(&session)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        lookup(&session).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.rotate(&session).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    lookup(&fresh).send().await?.error_for_status()?;
    let delete = app
        .client
        .delete(format!("{}/account", app.base))
        .bearer_auth(access(&adult))
        .json(&json!({"authorization_code":"unavailable"}));
    assert_eq!(delete.send().await?.status(), StatusCode::CONFLICT);
    app.household(
        &adult,
        Method::DELETE,
        &format!("/{}/members/{}", member(&family), member(&child)),
    )
    .send()
    .await?
    .error_for_status()?;
    assert_eq!(
        lookup(&fresh).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.rotate(&fresh).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn approvals_require_an_adult_and_stop_working_on_expiry_or_cancellation()
-> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("alex").await?;
    let family = app.create_family(&adult).await?;
    let child = app.session("sam").await?;
    let joined: Value = app
        .join_family(&child, &app.invitation(&adult, &family, "child").await?)
        .send()
        .await?
        .json()
        .await?;
    let start = || app.device("pairing").send();
    let challenge: Value = start().await?.json().await?;
    assert_eq!(
        app.approve(&child, &joined, &challenge)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    app.approve(&adult, &family, &challenge)
        .send()
        .await?
        .error_for_status()?;
    let approval: Value = app.preview(&challenge).send().await?.json().await?;
    let pending: Value = app
        .household(&adult, Method::GET, "")
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(pending["invitations"][0]["id"], approval["id"]);
    app.household(
        &adult,
        Method::DELETE,
        &format!(
            "/{}/invitations/{}",
            member(&family),
            approval["id"].as_str().unwrap()
        ),
    )
    .send()
    .await?
    .error_for_status()?;
    assert_eq!(
        app.claim(&challenge, &approval).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    let next: Value = start().await?.json().await?;
    app.approve(&adult, &family, &next)
        .send()
        .await?
        .error_for_status()?;
    let approval: Value = app.preview(&next).send().await?.json().await?;
    sqlx::query("UPDATE household_pairings SET expires_at=now()")
        .execute(&app.pool)
        .await?;
    assert_eq!(
        app.claim(&next, &approval).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn device_logout_removes_only_the_paired_child() -> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("alex").await?;
    let family = app.create_family(&adult).await?;
    let challenge: Value = app.device("pairing").send().await?.json().await?;
    app.approve(&adult, &family, &challenge)
        .send()
        .await?
        .error_for_status()?;
    let approval: Value = app.preview(&challenge).send().await?.json().await?;
    let session: Value = app
        .claim(&challenge, &approval)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    app.client
        .post(format!("{}/auth/logout", app.base))
        .json(&json!({"refresh_token":session["refresh_token"]}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        app.rotate(&session).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    let remaining: Value = app
        .household(&adult, Method::GET, "")
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(remaining, family);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn adult_pairing_is_role_bound_and_never_grants_private_cms_access() -> anyhow::Result<()> {
    let app = App::start().await?;
    let owner = app.session("owner").await?;
    let family = app.create_family(&owner).await?;
    let child: Value = app.device("pairing").send().await?.json().await?;
    let tablet: Value = app
        .device("adult-pairing")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let approve = |request: &Value| {
        app.household(
            &owner,
            Method::POST,
            &format!("/{}/pairings", member(&family)),
        )
        .json(&json!({"code":request["code"],"adult_name":"Tablet"}))
    };
    assert_eq!(approve(&child).send().await?.status(), StatusCode::CONFLICT);
    assert_eq!(
        app.approve(&owner, &family, &tablet).send().await?.status(),
        StatusCode::CONFLICT
    );
    approve(&tablet).send().await?.error_for_status()?;
    let preview: Value = app.preview(&tablet).send().await?.json().await?;
    assert_eq!(preview["role"], "adult");
    assert_eq!(preview["adult_name"], "Tablet");
    let session: Value = app
        .claim(&tablet, &preview)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let session: Value = app
        .rotate(&session)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        app.items(&session).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    let id = session["user_id"].as_str().unwrap();
    let admin = |method, path: &str| {
        app.client
            .request(method, format!("{}/device/household/{id}/{path}", app.base))
            .bearer_auth(access(&session))
    };
    assert_eq!(
        admin(Method::DELETE, &format!("members/{}", member(&family)))
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let invitation: Value = admin(Method::POST, "invitations")
        .json(&json!({"role":"adult"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let other = app.session("second").await?;
    let joined: Value = app
        .join_family(&other, &invitation)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    admin(Method::DELETE, &format!("members/{}", member(&joined)))
        .send()
        .await?
        .error_for_status()?;
    admin(Method::POST, "pairings")
        .json(&json!({"code":child["code"],"child_name":"Sam"}))
        .send()
        .await?
        .error_for_status()?;
    let child_preview: Value = app.preview(&child).send().await?.json().await?;
    let child_session: Value = app
        .claim(&child, &child_preview)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let child_id = child_session["user_id"].as_str().unwrap();
    let denied = app
        .device(&format!("household/{child_id}/invitations"))
        .bearer_auth(access(&child_session))
        .json(&json!({"role":"adult"}))
        .send()
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    admin(Method::DELETE, &format!("members/{child_id}"))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        app.rotate(&child_session).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    let pending: Value = admin(Method::POST, "invitations")
        .json(&json!({"role":"child"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    app.household(
        &owner,
        Method::DELETE,
        &format!("/{}/members/{id}", member(&family)),
    )
    .send()
    .await?
    .error_for_status()?;
    assert_eq!(
        app.join_family(&other, &pending).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.rotate(&session).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn planner_wait_observes_commits_across_devices_and_checks_membership() -> anyhow::Result<()>
{
    let app = App::start().await?;
    let owner = app.session("owner").await?;
    let other = app.session("other").await?;
    let family = app.create_family(&owner).await?;
    let path = format!("/{}/planner", member(&family));
    let changes = format!("{path}/changes/0");
    assert_eq!(
        app.household(&other, Method::GET, &changes)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.household(&owner, Method::GET, &format!("{path}/changes/-1"))
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );

    let challenge: Value = app.device("pairing").send().await?.json().await?;
    app.approve(&owner, &family, &challenge)
        .send()
        .await?
        .error_for_status()?;
    let preview = app.preview(&challenge).send().await?.json().await?;
    let tablet: Value = app
        .claim(&challenge, &preview)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = tablet["user_id"].as_str().unwrap();
    let device = |method, suffix: &str| {
        app.client
            .request(
                method,
                format!("{}/device/household/{id}/planner{suffix}", app.base),
            )
            .bearer_auth(access(&tablet))
    };
    let edit = |revision: i64| json!({"expected_revision":revision,"planner":{"tasks":[]}});

    let wait = app.household(&owner, Method::GET, &changes);
    let save = device(Method::PUT, "").json(&edit(0));
    let (wake, written) = tokio::try_join!(
        wait.timeout(std::time::Duration::from_secs(3)).send(),
        save.send()
    )?;
    written.error_for_status()?;
    assert_eq!(
        wake.error_for_status()?.json::<Value>().await?,
        json!({"revision":1})
    );

    app.household(&owner, Method::PUT, &path)
        .json(&edit(1))
        .send()
        .await?
        .error_for_status()?;
    let catch_up = device(Method::GET, "/changes/1")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(catch_up.json::<Value>().await?, json!({"revision":2}));
    app.household(
        &owner,
        Method::DELETE,
        &format!("/{}/members/{id}", member(&family)),
    )
    .send()
    .await?
    .error_for_status()?;
    assert_eq!(
        device(Method::GET, "/changes/0").send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn notification_choices_belong_only_to_the_authenticated_membership() -> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("parent").await?;
    let family = app.create_family(&adult).await?;
    let challenge = app.device("pairing").send().await?.json().await?;
    app.approve(&adult, &family, &challenge)
        .send()
        .await?
        .error_for_status()?;
    let approval = app.preview(&challenge).send().await?.json().await?;
    let child: Value = app
        .claim(&challenge, &approval)
        .send()
        .await?
        .json()
        .await?;
    let child_id = child["user_id"].as_str().unwrap();
    let route = |id: &str| format!("/{id}/notifications");
    let own = route(member(&family));
    let paired = |method, id: &str| {
        app.client
            .request(
                method,
                format!("{}/device/household{}", app.base, route(id)),
            )
            .bearer_auth(access(&child))
    };
    let disable = json!({"kind":"homework","enabled":false});
    for method in [Method::GET, Method::PUT] {
        assert_eq!(
            app.household(&adult, method.clone(), &route(child_id))
                .json(&disable)
                .send()
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            paired(method, member(&family))
                .json(&disable)
                .send()
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    paired(Method::PUT, child_id)
        .json(&disable)
        .send()
        .await?
        .error_for_status()?;
    let prefs: Value = paired(Method::GET, child_id)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(prefs["homework"], false);
    let prefs: Value = app
        .household(&adult, Method::PUT, &own)
        .json(&json!({"kind":"chore","enabled":false}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(prefs["homework"], true);
    assert_eq!(prefs["chore"], false);
    let second_session = app.session("parent").await?;
    let changed: Value = app
        .household(&second_session, Method::PUT, &own)
        .json(&disable)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        changed,
        json!({"chore":false,"homework":false,"reminder":true,"todo":true})
    );
    let planner: Value = app
        .household(
            &adult,
            Method::GET,
            &format!("/{}/planner", member(&family)),
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(planner["revision"], 0);
    app.household(
        &adult,
        Method::DELETE,
        &format!("/{}/members/{child_id}", member(&family)),
    )
    .send()
    .await?
    .error_for_status()?;
    assert_eq!(
        paired(Method::GET, child_id).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn calendar_links_are_adult_managed_and_only_include_live_activities() -> anyhow::Result<()> {
    let app = App::start().await?;
    let adult = app.session("parent").await?;
    let family = app.create_family(&adult).await?;
    let path = format!("/{}/calendar-links", member(&family));
    let child = app.session("kid").await?;
    let invitation = app.invitation(&adult, &family, "child").await?;
    let joined: Value = app
        .join_family(&child, &invitation)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let child_path = format!("/{}/calendar-links", member(&joined));
    for method in [Method::GET, Method::POST] {
        assert_eq!(
            app.household(&child, method, &child_path)
                .send()
                .await?
                .status(),
            403
        );
    }
    let issued = app
        .household(&adult, Method::POST, &path)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(issued.headers()["cache-control"], "no-store");
    let link: Value = issued.json().await?;
    let url = format!(
        "{}/calendars/{}.ics",
        app.base,
        link["token"].as_str().unwrap()
    );
    assert_eq!(
        app.household(&adult, Method::POST, &path)
            .send()
            .await?
            .status(),
        409
    );
    let list: Value = app
        .household(&adult, Method::GET, &path)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(list, json!([{"id":link["id"],"issuer":member(&family)}]));
    let day = json!({"year":2026,"month":12,"day":14});
    let private = "DO NOT SHARE";
    let activity = json!({"id":uuid::Uuid::new_v4(),"title":"Skate, jump;\r\nATTENDEE:trap","firstDay":day,"lastDay":day,
        "time":{"start":"17:00","end":"18:00","zone":"Europe/Stockholm"},
        "recurrence":{"frequency":"biweekly","until":{"year":2027,"month":4,"day":5},"skipped":[day]},
        "packingItems":[private],"sourceNote":private});
    let holiday = json!({"id":uuid::Uuid::new_v4(),"title":"Ö".repeat(90),"firstDay":day,"lastDay":{"year":2026,"month":12,"day":31}});
    let planner = format!("/{}/planner", member(&family));
    let write = |revision, activities: Value| {
        app.household(&adult, Method::PUT, &planner).json(
            &json!({"expected_revision":revision,"planner":{"activities":activities,
            "calendarFeed":{"events":[private]},"tasks":[private],"recentlyDeleted":[private]}}),
        )
    };
    write(0, json!([activity, holiday]))
        .send()
        .await?
        .error_for_status()?;
    let feed = app.client.get(&url).send().await?.error_for_status()?;
    assert_eq!(
        feed.headers()["content-type"],
        "text/calendar; charset=utf-8"
    );
    assert_eq!(feed.headers()["cache-control"], "no-store");
    let body = feed.text().await?;
    assert!(!body.contains(private) && !body.contains("\nATTENDEE:"));
    assert!(body.contains("SUMMARY:Skate\\, jump\\;\\nATTENDEE:trap\r\n"));
    assert!(body.contains("DTSTART;TZID=Europe/Stockholm:20261214T170000\r\n"));
    assert!(body.contains("RRULE:FREQ=WEEKLY;INTERVAL=2;UNTIL=20270405T215959Z\r\n"));
    assert!(body.contains("EXDATE;TZID=Europe/Stockholm:20261214T170000\r\n"));
    assert!(body.contains("DTEND;VALUE=DATE:20270101\r\n"));
    assert!(body.split("\r\n").all(|line| line.len() <= 75));
    assert!(body.replace("\r\n ", "").contains(&"Ö".repeat(90)));
    write(1, json!([])).send().await?.error_for_status()?;
    assert!(
        !app.client
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?
            .contains("VEVENT")
    );
    let id = link["id"].as_str().unwrap();
    let other = app.session("unrelated").await?;
    let separate = app.create_family(&other).await?;
    for (user, base) in [
        (&child, child_path),
        (&other, format!("/{}/calendar-links", member(&separate))),
    ] {
        assert!(
            !app.household(user, Method::DELETE, &format!("{base}/{id}"))
                .send()
                .await?
                .status()
                .is_success()
        );
    }
    assert_eq!(app.client.get(&url).send().await?.status(), 200);
    assert_eq!(
        app.household(&adult, Method::DELETE, &format!("{path}/{id}"))
            .send()
            .await?
            .status(),
        204
    );
    assert_eq!(app.client.get(&url).send().await?.status(), 404);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database and OpenSSL"]
async fn linking_a_device_combines_task_recipients_but_keeps_access_separate() -> anyhow::Result<()>
{
    let app = App::start().await?;
    let owner = app.session("owner").await?;
    let family = app.create_family(&owner).await?;
    let person = member(&family);
    let pairing = |challenge: &Value| {
        app.household(&owner, Method::POST, &format!("/{person}/pairings"))
            .json(&json!({"code":challenge["code"],"adult_name":"Tablet"}))
    };
    let first: Value = app.device("adult-pairing").send().await?.json().await?;
    pairing(&first).send().await?.error_for_status()?;
    let preview = app.preview(&first).send().await?.json().await?;
    let device: Value = app
        .claim(&first, &preview)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = device["user_id"].as_str().unwrap();
    let planner = format!("/{person}/planner");
    let tasks = json!([{"assigneeID":id.to_uppercase(),"reminder":{"memberIDs":[id,person.to_uppercase()],"minute":15}},{"title":"keep","assigneeID":person}]);
    let write = |version: i64| {
        app.household(&owner, Method::PUT, &planner)
            .json(&json!({"expected_revision":version,"planner":{"tasks":tasks,"other":"keep"}}))
    };
    write(0).send().await?.error_for_status()?;
    let link = |target: &str| {
        app.client
            .post(format!(
                "{}/device/household/{id}/members/{id}/person",
                app.base
            ))
            .bearer_auth(access(&device))
            .json(&json!({"person_id":target}))
    };
    let stranger = app.session("elsewhere").await?;
    let other = app.create_family(&stranger).await?;
    assert_eq!(
        link(member(&other)).send().await?.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(link(id).send().await?.status(), StatusCode::CONFLICT);
    link(person).send().await?.error_for_status()?;
    assert_eq!(link(person).send().await?.status(), StatusCode::CONFLICT);
    let read: Value = app
        .household(&owner, Method::GET, &planner)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(read["revision"], 2);
    assert_eq!(
        read["planner"],
        json!({"tasks":[{"assigneeID":person.to_uppercase(),"reminder":{"memberIDs":[person.to_uppercase()],"minute":15}},tasks[1]],"other":"keep"})
    );
    assert_eq!(write(1).send().await?.status(), StatusCode::CONFLICT);
    let stale: Value = write(2).send().await?.error_for_status()?.json().await?;
    assert_eq!(stale["planner"], read["planner"]);
    let roster = || {
        app.client
            .get(format!("{}/device/household", app.base))
            .bearer_auth(access(&device))
    };
    let legacy: Value = roster().send().await?.json().await?;
    assert!(legacy["members"][1].get("device").is_none());
    let home: Value = roster()
        .header("Homepoint-People", "1")
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(home["membership_id"], id);
    let tablet = home["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap();
    assert_eq!(tablet["person_id"], person);
    assert_eq!(tablet["person_name"], "Alex");
    let child: Value = app.device("pairing").send().await?.json().await?;
    let approve = |data: Value| {
        app.household(&owner, Method::POST, &format!("/{person}/pairings"))
            .json(&data)
    };
    assert_eq!(
        approve(json!({"code":child["code"],"child_name":"Mini","person_id":person}))
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let next: Value = app.device("adult-pairing").send().await?.json().await?;
    approve(json!({"code":next["code"],"adult_name":"Phone","person_id":person}))
        .send()
        .await?
        .error_for_status()?;
    let preview = app.preview(&next).send().await?.json().await?;
    let second = app
        .claim(&next, &preview)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    app.household(&owner, Method::DELETE, &format!("/{person}/members/{id}"))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(roster().send().await?.status(), StatusCode::UNAUTHORIZED);
    let remaining: Value = app
        .client
        .get(format!("{}/device/household", app.base))
        .bearer_auth(access(&second))
        .header("Homepoint-People", "1")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        remaining["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == second["user_id"] && m["person_id"] == person)
    );
    Ok(())
}
