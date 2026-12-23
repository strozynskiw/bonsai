//! Skills: read one, turn it on or off, and add one after reading it.
use super::*;
use crate::resource::repository::{self, WriteMode};
use crate::resource::skill::{
    BuiltinSkillState, SkillDef, SkillRegistry, SkillScope, parse_skill_text, set_skill_disabled,
};

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum SkillChange {
    Enable {
        name: String,
        on: bool,
    },
    /// Parse the text and say what it would add, writing nothing.
    Review {
        content: String,
    },
    Add {
        scope: Scope,
        content: String,
    },
    Delete {
        name: String,
    },
}

pub(in crate::server::http) async fn list(context: ApiRequest) -> Result<Response> {
    let library = Library::open(&context).await?;
    Ok(response(catalog(&library).await?))
}

/// One skill's full instructions.
pub(in crate::server::http) async fn read(
    context: ApiRequest,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Result<Response> {
    let library = Library::open(&context).await?;
    let registry = registry(&library).await?;
    let builtin = crate::resource::builtin::builtin_skill_defs();
    let skill = own(&registry, &name)
        .or_else(|| registry.get(&name))
        .or_else(|| {
            builtin
                .iter()
                .map(|(skill, _)| skill)
                .find(|s| s.name == name)
        })
        .ok_or(Failure(StatusCode::NOT_FOUND, "skill_not_found"))?;
    let place = (!skill.is_builtin()).then(|| library.place(&skill.source_path));
    Ok(response(
        json!({"name": skill.name, "description": skill.description,
        "body": skill.body, "truncated": skill.truncated, "place": place}),
    ))
}

pub(in crate::server::http) async fn change(context: ApiRequest, req: Request) -> Result<Response> {
    let api = &context.api;
    let _lock = api.0.mutations.lock().await;
    let library = Library::open(&context).await?;
    match body::<SkillChange>(req).await? {
        SkillChange::Enable { name, on } => {
            let scope = registry(&library)
                .await?
                .scope_for(&name)
                .ok_or(Failure(StatusCode::NOT_FOUND, "skill_not_found"))?;
            let (root, home, trusted) =
                (library.root.clone(), library.home.clone(), library.trusted);
            blocking(move || set_skill_disabled(&root, &home, &name, !on, scope, trusted))
                .await?
                .map_err(|error| {
                    if scope == SkillScope::Project && on {
                        tracing::warn!(%error, "skill not enabled");
                        return Failure(StatusCode::CONFLICT, "skill_disabled_globally");
                    }
                    not_saved(error)
                })?;
        }
        SkillChange::Review { content } => {
            return Ok(match parse_skill_text(&content) {
                Ok(skill) => {
                    let taken = registry(&library).await?.scope_for(&skill.name).is_some();
                    response(json!({"name": skill.name, "description": skill.description,
                        "body": skill.body, "truncated": skill.truncated,
                        "conditional": skill.activation.is_some(), "taken": taken}))
                }
                Err(error) => unusable(&context, &error),
            });
        }
        SkillChange::Add { scope, content } => {
            let skill = match parse_skill_text(&content) {
                Ok(skill) => skill,
                Err(error) => return Ok(unusable(&context, &error)),
            };
            if registry(&library).await?.scope_for(&skill.name).is_some() {
                return Err(Failure(StatusCode::CONFLICT, "library_name_taken"));
            }
            let folder = crate::util::slug::slugify(&skill.name);
            if folder.is_empty() {
                return Err(Failure(StatusCode::BAD_REQUEST, "invalid_skill"));
            }
            let path = library
                .dir(scope)?
                .join("skills")
                .join(folder)
                .join("SKILL.md");
            blocking(move || repository::write_text(&path, &content, WriteMode::CreateNew))
                .await?
                .map_err(not_saved)?;
        }
        SkillChange::Delete { name } => {
            let path = own(&registry(&library).await?, &name)
                .map(|skill| skill.source_path.clone())
                .ok_or(Failure(StatusCode::NOT_FOUND, "skill_not_found"))?;
            blocking(move || {
                repository::remove_file(&path)?;
                // Files next to it stay, and so does their folder.
                if let Some(folder) = path.parent() {
                    let _ = std::fs::remove_dir(folder);
                }
                std::io::Result::Ok(())
            })
            .await?
            .map_err(not_saved)?;
        }
    }
    Ok(response(catalog(&library).await?))
}

/// A skill from a file, turned on or off, but never a built-in one.
fn own<'a>(registry: &'a SkillRegistry, name: &str) -> Option<&'a SkillDef> {
    registry
        .user_skills()
        .chain(registry.disabled_user_skills())
        .find(|skill| skill.name == name)
}

fn unusable(context: &ApiRequest, error: &anyhow::Error) -> Response {
    error_with(
        StatusCode::BAD_REQUEST,
        "invalid_skill",
        &error.to_string(),
        &context.id.request,
    )
}

async fn registry(library: &Library) -> Result<SkillRegistry> {
    let library = library.clone();
    blocking(move || {
        SkillRegistry::load_from_with_project_resources(
            &library.root,
            &library.home,
            library.trusted,
        )
    })
    .await
}

async fn catalog(library: &Library) -> Result<Value> {
    let registry = registry(library).await?;
    let row = |skill: &SkillDef, enabled: bool| {
        json!({"name": skill.name, "description": skill.description,
            "origin": if skill.is_global() { "global" } else { "project" },
            "enabled": enabled, "active": enabled, "hint": null,
            "place": library.place(&skill.source_path)})
    };
    let mut skills: Vec<Value> = registry.user_skills().map(|s| row(s, true)).collect();
    skills.extend(registry.disabled_user_skills().map(|s| row(s, false)));
    skills.extend(
        registry
            .builtin_status()
            .iter()
            // A skill of the operator's own replaces it under the same name.
            .filter(|status| status.state != BuiltinSkillState::Shadowed)
            .map(|status| {
                json!({"name": status.name, "description": status.description,
                    "origin": "builtin", "enabled": status.state != BuiltinSkillState::Disabled,
                    "active": status.state.is_active(), "hint": status.activation_hint,
                    "place": null})
            }),
    );
    Ok(json!({"trusted": library.trusted, "skills": skills}))
}
