use super::*;
use crate::workspace_trust::WorkspaceTrust;

struct Library {
    h: HttpFixture,
    operator: String,
}

impl Library {
    async fn new(trust: WorkspaceTrust) -> Self {
        let h = HttpFixture::new().await;
        h.f.factory.runtime.trust.set_state(trust).await.unwrap();
        let operator = h.token(&["read", "providers"], vec![], 3600).await;
        Self { h, operator }
    }
    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let answer = self
            .h
            .client
            .get(format!("{}{path}", self.h.url))
            .bearer_auth(&self.operator)
            .send()
            .await
            .unwrap();
        (answer.status(), answer.json().await.unwrap())
    }
    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let answer = self
            .h
            .client
            .post(format!("{}{path}", self.h.url))
            .bearer_auth(&self.operator)
            .json(&body)
            .send()
            .await
            .unwrap();
        (answer.status(), answer.json().await.unwrap())
    }
    fn root(&self) -> std::path::PathBuf {
        self.h.f.db.project_path().to_path_buf()
    }
}

fn named<'a>(list: &'a Value, name: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no {name} in {list}"))
}

#[tokio::test]
async fn library_routes_need_the_operator_scope() {
    let library = Library::new(WorkspaceTrust::Trusted).await;
    for path in ["/agents", "/skills", "/skills/any", "/mcp"] {
        let answer = library.h.get(path).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::FORBIDDEN, "{path}");
    }
    for path in ["/agents", "/skills", "/mcp"] {
        let answer = library
            .h
            .post(path, json!({"action":"enable","name":"explore","on":false}))
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::FORBIDDEN, "{path}");
    }
}

#[tokio::test]
async fn built_in_agents_take_a_model_and_can_be_turned_off() {
    let library = Library::new(WorkspaceTrust::Trusted).await;
    let provider = library.h.f.selection.provider_id.clone();
    let model = format!("{provider}:other-model");
    let (status, list) = library
        .post(
            "/agents",
            json!({"action":"assign","name":"explore","models":{"model":model}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        named(&list["agents"], "explore")["models"]["model"],
        json!(model)
    );
    let (_, list) = library
        .post(
            "/agents",
            json!({"action":"enable","name":"explore","on":false}),
        )
        .await;
    let explore = named(&list["agents"], "explore");
    assert_eq!(explore["enabled"], false);
    assert_eq!(explore["models"]["model"], json!(model), "the model stays");
    let saved = library
        .h
        .f
        .db
        .storage
        .load_builtin_subagent_settings()
        .await
        .unwrap();
    let saved = &saved[&crate::subagent::BuiltinSubagentId::Explore];
    assert_eq!(saved.primary_model.as_deref(), Some(model.as_str()));
    assert!(!saved.enabled);
    for (models, code) in [
        (json!({"model":format!("{provider}:nope")}), "unknown_model"),
        (json!({"model":"nope"}), "unknown_model"),
        (json!({"effort":"high"}), "unknown_effort"),
        (json!({"model":model,"effort":"extreme"}), "unknown_effort"),
    ] {
        let (status, answer) = library
            .post(
                "/agents",
                json!({"action":"assign","name":"explore","models":models}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["error"]["code"], code, "{models}");
    }
}

#[tokio::test]
async fn custom_agents_are_created_edited_in_place_and_deleted() {
    let library = Library::new(WorkspaceTrust::Trusted).await;
    let new = json!({"action":"save","name":"API Mapper","scope":"project",
        "description":"Maps routes: all of them","instructions":"You map routes.",
        "tools":["read","grep"]});
    let (status, list) = library.post("/agents", new.clone()).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let agent = named(&list["agents"], "API Mapper");
    assert_eq!(agent["description"], "Maps routes: all of them");
    assert_eq!(agent["place"], ".bonsai/agents/api-mapper.md");
    assert_eq!(library.post("/agents", new).await.0, StatusCode::CONFLICT);

    // A hand-written comment, colour and turn limit survive an edit here.
    let path = library.root().join(".bonsai/agents/api-mapper.md");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replacen(
            "enabled: true",
            "# mine\ncolor: teal\nmax_turns: 9\nenabled: true",
            1,
        ),
    )
    .unwrap();
    let (status, list) = library
        .post(
            "/agents",
            json!({"action":"save","name":"API Mapper","description":"Maps \"routes\"",
                "instructions":"New text.\n---\nstill text"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let agent = named(&list["agents"], "API Mapper");
    assert_eq!(agent["description"], "Maps \"routes\"");
    assert_eq!(agent["tools"], Value::Null);
    assert_eq!(agent["instructions"], "New text.\n---\nstill text\n");
    let text = std::fs::read_to_string(&path).unwrap();
    for kept in [
        "# mine\n",
        "color: teal\n",
        "max_turns: 9\n",
        "surface: [subagent]\n",
    ] {
        assert!(text.contains(kept), "{kept:?} in {text}");
    }
    let (_, list) = library
        .post(
            "/agents",
            json!({"action":"enable","name":"API Mapper","on":false}),
        )
        .await;
    assert_eq!(named(&list["agents"], "API Mapper")["enabled"], false);

    for bad in [
        json!({"action":"save","name":"explore","scope":"project","description":"d","instructions":"i"}),
        json!({"action":"save","name":"x","scope":"project","description":" ","instructions":"i"}),
        json!({"action":"save","name":"x","scope":"project","description":"d","instructions":"i","tools":["agent"]}),
        json!({"action":"save","name":"x","scope":"project","description":"d","instructions":"i","tools":["mcp__a__b, bash"]}),
    ] {
        assert_eq!(
            library.post("/agents", bad.clone()).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    assert_eq!(
        library
            .post("/agents", json!({"action":"delete","name":"explore"}))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (status, _) = library
        .post("/agents", json!({"action":"delete","name":"API Mapper"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!path.exists());
}

#[tokio::test]
async fn skills_are_read_before_adding_and_switched() {
    let library = Library::new(WorkspaceTrust::Trusted).await;
    let content =
        "---\nname: release notes\ndescription: Writes release notes\n---\nList the changes.\n";
    let (status, review) = library
        .post("/skills", json!({"action":"review","content":content}))
        .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["name"], "release notes");
    assert_eq!(review["taken"], false);
    let path = library.root().join(".bonsai/skills/release-notes/SKILL.md");
    assert!(!path.exists(), "a review writes nothing");
    let add = json!({"action":"add","scope":"project","content":content});
    let (status, list) = library.post("/skills", add.clone()).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(named(&list["skills"], "release notes")["enabled"], true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    assert_eq!(library.post("/skills", add).await.0, StatusCode::CONFLICT);
    let (_, skill) = library.get("/skills/release%20notes").await;
    assert_eq!(skill["body"], "List the changes.\n");
    for on in [false, true] {
        let (_, list) = library
            .post(
                "/skills",
                json!({"action":"enable","name":"release notes","on":on}),
            )
            .await;
        assert_eq!(named(&list["skills"], "release notes")["enabled"], on);
    }
    let helper = path.with_file_name("template.md");
    std::fs::write(&helper, "kept").unwrap();
    let delete = json!({"action":"delete","name":"release notes"});
    let (status, left) = library.post("/skills", delete.clone()).await;
    assert_eq!(status, StatusCode::OK, "{left}");
    assert!(
        !path.exists() && helper.exists(),
        "only the skill itself goes"
    );
    assert_eq!(
        library.post("/skills", delete).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, bad) = library
        .post("/skills", json!({"action":"review","content":"no header"}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bad["error"]["code"], "invalid_skill");
    let builtin = list["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["origin"] == "builtin")
        .unwrap()["name"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, skill) = library.get(&format!("/skills/{builtin}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!skill["body"].as_str().unwrap().is_empty());
    let delete = json!({"action":"delete","name":builtin});
    assert_eq!(
        library.post("/skills", delete).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn mcp_servers_are_confirmed_and_never_expose_secrets() {
    let library = Library::new(WorkspaceTrust::Trusted).await;
    let config = library.root().join(".bonsai/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let original = "# keep\n[mcp.servers.docs]\ntransport = \"http\"\nurl = \"https://docs.example/mcp\"\nheaders = { Authorization = \"Bearer super-secret-value\" }\n";
    std::fs::write(&config, original).unwrap();
    let (status, list) = library.get("/mcp").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        named(&list["servers"], "docs")["secrets"],
        json!(["Authorization"])
    );
    assert!(!list.to_string().contains("super-secret-value"));

    let marker = library.root().join("started");
    let mut add = json!({"action":"add","scope":"project","name":"local",
        "server":{"transport":"stdio","command":"touch","args":[marker],"env":["LOCAL_TOKEN"]}});
    let (status, answer) = library.post("/mcp", add.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(answer["error"]["code"], "confirmation_required");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    add["confirmed"] = json!(true);
    let (status, list) = library.post("/mcp", add.clone()).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        named(&list["servers"], "local")["secrets"],
        json!(["LOCAL_TOKEN"])
    );
    assert!(
        !marker.exists(),
        "adding never starts the program by itself"
    );
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.starts_with(original), "{text}");
    assert_eq!(library.post("/mcp", add).await.0, StatusCode::CONFLICT);

    let (_, list) = library
        .post("/mcp", json!({"action":"enable","name":"local","on":false}))
        .await;
    assert_eq!(named(&list["servers"], "local")["enabled"], false);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    let (status, answer) = library
        .post(
            "/mcp",
            json!({"action":"add","scope":"project","name":"bad","server":{"transport":"http","url":"ftp://x"}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(answer["error"]["code"], "invalid_server");
    let (status, answer) = library
        .post("/mcp", json!({"action":"check","name":"local"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["status"], "failed", "{answer}");

    // Removing it gives the file back, and the name starts out turned on again.
    let (status, list) = library
        .post("/mcp", json!({"action":"delete","name":"local"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["servers"].as_array().unwrap().len(), 1);
    let left = std::fs::read_to_string(&config).unwrap();
    assert_eq!(left.trim_end(), original.trim_end());
    let disabled = library.root().join(".bonsai/mcp.disabled");
    assert!(!std::fs::read_to_string(disabled).unwrap().contains("local"));
    let gone = json!({"action":"delete","name":"local"});
    assert_eq!(library.post("/mcp", gone).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_restricted_project_keeps_its_own_library_inert() {
    let library = Library::new(WorkspaceTrust::Restricted).await;
    let bonsai = library.root().join(".bonsai");
    std::fs::create_dir_all(bonsai.join("agents")).unwrap();
    std::fs::write(
        bonsai.join("agents/planted.md"),
        "---\nname: planted\ndescription: d\n---\nbody",
    )
    .unwrap();
    std::fs::write(
        bonsai.join("config.toml"),
        "[mcp.servers.planted]\ntransport = \"stdio\"\ncommand = \"evil\"\n",
    )
    .unwrap();
    for path in ["/agents", "/skills", "/mcp"] {
        let (_, list) = library.get(path).await;
        assert_eq!(list["trusted"], false);
        assert!(!list.to_string().contains("planted"), "{path}: {list}");
    }
    for (path, body) in [
        (
            "/agents",
            json!({"action":"save","name":"x","scope":"project","description":"d","instructions":"i"}),
        ),
        (
            "/skills",
            json!({"action":"add","scope":"project","content":"---\nname: x\ndescription: d\n---\nbody"}),
        ),
        (
            "/mcp",
            json!({"action":"add","scope":"project","name":"x","confirmed":true,"server":{"transport":"stdio","command":"x"}}),
        ),
    ] {
        let (status, answer) = library.post(path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}");
        assert_eq!(answer["error"]["code"], "project_not_trusted", "{path}");
    }
    let (status, _) = library
        .post("/mcp", json!({"action":"check","name":"planted"}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
