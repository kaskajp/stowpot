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
