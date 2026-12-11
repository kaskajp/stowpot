use stowpot_client::{Client, Content, Error, ItemInput, ItemList};
use uuid::Uuid;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut args = std::env::args().skip(1);
    let origin = args.next().expect("fixture origin");
    let id = args.next().expect("fixture ID").parse::<Uuid>().unwrap();
    let client = Client::new(&origin, "fixture").unwrap();
    let item = ItemInput {
        title: "Desk lamp".to_owned(),
        content: Content::Markdown("In the study".to_owned()),
        tags: vec![],
        content_type: None,
    };
    client
        .list_items(&ItemList {
            q: Some("desk lamp".to_owned()),
            archived: Some(false),
            limit: Some(5),
            ..ItemList::default()
        })
        .await
        .unwrap();
    assert_eq!(
        client
            .create_item(&item, Some("lamp-1"))
            .await
            .unwrap()
            .summary
            .id,
        id
    );
    let error = client.revise_item(id, 1, &item).await.unwrap_err();
    assert!(matches!(error,
        Error::Api { status: 409, code: Some(code), .. } if code == "conflict"
    ));
}
