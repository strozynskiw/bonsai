use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;

use crate::todo::{SharedTodoStore, TodoItem, TodoStatus};
use crate::tool::schema::{
    array_property, object, parse_args_with_schema, string_enum_property, string_property,
};
use crate::tool::{Tool, ToolOutput};

#[derive(Deserialize)]
struct TodoWriteArgs {
    todos: Vec<TodoItem>,
}

pub struct TodoWriteTool {
    todo_store: SharedTodoStore,
}

impl TodoWriteTool {
    pub fn new(todo_store: SharedTodoStore) -> Self {
        Self { todo_store }
    }
}

#[async_trait]
impl Tool for TodoWriteTool {
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::LocalState
    }

    fn name(&self) -> &str {
        "todowrite"
    }

    fn description(&self) -> &str {
        "Track nontrivial work. Replace the whole list alongside the work, only when it changes. Keep unfinished and completed tasks."
    }

    fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
        crate::tool::ParallelPolicy::Serialized
    }

    fn parameters_schema(&self) -> serde_json::Value {
        object(
            [(
                "todos",
                array_property(
                    "All tasks, at most one in_progress",
                    object(
                        [
                            ("content", string_property("Short, stable task name")),
                            (
                                "status",
                                string_enum_property(
                                    "Task status",
                                    &["pending", "in_progress", "completed", "cancelled"],
                                ),
                            ),
                        ],
                        &["content", "status"],
                    ),
                ),
            )],
            &["todos"],
        )
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        let args: TodoWriteArgs =
            parse_args_with_schema("todowrite", args, Some(&self.parameters_schema()))?;
        let mut items = Vec::with_capacity(args.todos.len());
        let mut in_progress_count = 0;
        for item in &args.todos {
            let content = item.content.trim().to_string();
            if content.is_empty() {
                anyhow::bail!("todo content must not be empty");
            }
            if matches!(item.status, TodoStatus::InProgress) {
                in_progress_count += 1;
            }
            items.push(TodoItem {
                content,
                status: item.status,
            });
        }

        if in_progress_count > 1 {
            anyhow::bail!("only one todo may be in_progress at a time");
        }

        let mut store = self.todo_store.lock().await;
        // An identical resend is pure bookkeeping churn (observed live: 44
        // todowrite calls for 12 tasks, many byte-identical). Succeed without
        // touching the store and teach the cheaper cadence.
        if store.todos() == items.as_slice() {
            return Ok(ToolOutput::Text(
                "Todo list unchanged — this is identical to the current list, so nothing was \
                 recorded. Call todowrite only when an item's status or content changes, and \
                 batch it into the same turn as the work itself."
                    .to_string(),
            ));
        }
        // The list is whole-replace, and models routinely resend only the
        // current step, silently discarding everything not yet finished
        // (observed live in multi-phase runs, where only the active phase's
        // items ever survived). Apply the write — the model may genuinely be
        // replanning — but name what fell out so an accidental drop is
        // corrected on the next call instead of vanishing.
        let dropped_unfinished: Vec<String> = store
            .todos()
            .iter()
            .filter(|existing| {
                matches!(
                    existing.status,
                    TodoStatus::Pending | TodoStatus::InProgress
                ) && !items.iter().any(|item| item.content == existing.content)
            })
            .map(|existing| existing.content.clone())
            .collect();
        store.set_todos(items);

        // Lead with the outcome so even a truncated preview explains what
        // happened. Clearing the entire list is a replacement too.
        let mut result = String::new();
        let removed = dropped_unfinished.len();
        if removed > 0 {
            let suffix = if removed == 1 { "" } else { "s" };
            result.push_str(&format!(
                "Removed {removed} open task{suffix}\n{}\n\
                 todowrite replaces the entire list. If this was unintentional, \
                 resend the full list including unfinished and completed tasks.\n\n",
                dropped_unfinished.join("; ")
            ));
        }
        if store.todos().is_empty() {
            result.push_str("Todo list cleared.");
        } else {
            append_updated_list(&mut result, store.todos());
        }

        Ok(ToolOutput::Text(result))
    }
}

fn append_updated_list(text: &mut String, items: &[TodoItem]) {
    text.push_str("Todo list updated:");
    for todo in items {
        text.push_str(&format!("\n- [{:?}] {}", todo.status, todo.content));
    }
}

/// Confirm the receipt repeats the exact tasks already present in the
/// assistant's tool arguments. Any warning or transformed task must survive.
pub(crate) fn echoes_request(arguments: &str, text: &str) -> bool {
    if !text.starts_with("Todo list updated:\n") || !arguments.trim_start().starts_with('{') {
        return false;
    }
    let Ok(args) = serde_json::from_str::<TodoWriteArgs>(arguments) else {
        return false;
    };
    // Embedded row separators could mimic a different set of tasks.
    if args
        .todos
        .iter()
        .any(|task| task.content.contains(['\n', '\r']))
    {
        return false;
    }
    let mut expected = String::new();
    append_updated_list(&mut expected, &args.todos);
    expected == text
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Mutex;

    #[tokio::test]
    async fn malformed_todowrite_item_keeps_the_whole_list_and_names_required_fields() {
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store.clone());
        tool.execute(serde_json::json!({"todos": [
            {"content":"Read", "status":"in_progress"},
            {"content":"Edit", "status":"pending"},
            {"content":"Test", "status":"pending"}
        ]}))
        .await
        .unwrap();
        let before = store.lock().await.todos().to_vec();
        let error = tool
            .execute(serde_json::json!({"todos": [
                {"content":"Read", "status":"completed"},
                {"},{":"Edit"}
            ]}))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(store.lock().await.todos(), before);
        for detail in [
            "todowrite",
            "content (required",
            "status (required",
            "},{",
            "missing field",
        ] {
            assert!(error.contains(detail), "{error}");
        }
        let schema = tool.parameters_schema();
        assert!(
            schema["properties"]["todos"]["description"]
                .as_str()
                .unwrap()
                .contains("one in_progress")
        );
    }

    #[tokio::test]
    async fn updates_todo_store() {
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store.clone());
        let result = tool
            .execute(serde_json::json!({
                "todos": [{"content": "Ship feature", "status": "in_progress"}]
            }))
            .await
            .unwrap();
        assert!(matches!(result, ToolOutput::Text(_)));
        assert_eq!(store.lock().await.todos().len(), 1);
    }

    #[tokio::test]
    async fn identical_resend_succeeds_with_unchanged_hint() {
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store.clone());
        let list = serde_json::json!({
            "todos": [
                {"content": "Ship feature", "status": "in_progress"},
                {"content": "Write tests", "status": "pending"}
            ]
        });
        tool.execute(list.clone()).await.unwrap();

        let result = tool.execute(list).await.unwrap();
        let ToolOutput::Text(text) = result else {
            panic!("expected text output");
        };
        assert!(text.contains("unchanged"), "{text}");
        assert_eq!(store.lock().await.todos().len(), 2);

        // A real status change still lands normally.
        let updated = tool
            .execute(serde_json::json!({
                "todos": [
                    {"content": "Ship feature", "status": "completed"},
                    {"content": "Write tests", "status": "in_progress"}
                ]
            }))
            .await
            .unwrap();
        let ToolOutput::Text(text) = updated else {
            panic!("expected text output");
        };
        assert!(text.contains("Todo list updated"), "{text}");
    }

    #[tokio::test]
    async fn replace_dropping_unfinished_items_applies_but_names_the_drop() {
        // Whole-list replaces that resend only the current step silently lose
        // every other unfinished item; the write must land (replanning is
        // legitimate) but the result must name what fell out so an accidental
        // drop gets corrected.
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store.clone());
        tool.execute(serde_json::json!({
            "todos": [
                {"content": "Phase 1: caesar", "status": "completed"},
                {"content": "Phase 2: rpn", "status": "in_progress"},
                {"content": "Phase 3: csv", "status": "pending"}
            ]
        }))
        .await
        .unwrap();

        let result = tool
            .execute(serde_json::json!({
                "todos": [
                    {"content": "Phase 3: csv", "status": "in_progress"}
                ]
            }))
            .await
            .unwrap();
        let ToolOutput::Text(text) = result else {
            panic!("expected text output");
        };
        // The write applied…
        assert_eq!(store.lock().await.todos().len(), 1);
        // …and the dropped unfinished item is named; the completed one is not.
        assert!(text.starts_with("Removed 1 open task\n"), "{text}");
        assert!(text.contains("Phase 2: rpn"), "{text}");
        assert!(!text.contains("Phase 1: caesar"), "{text}");

        // A replace that carries items forward (status-only changes) stays quiet.
        let result = tool
            .execute(serde_json::json!({
                "todos": [
                    {"content": "Phase 3: csv", "status": "completed"}
                ]
            }))
            .await
            .unwrap();
        let ToolOutput::Text(text) = result else {
            panic!("expected text output");
        };
        assert!(text.starts_with("Todo list updated:"), "{text}");
    }

    #[tokio::test]
    async fn ignores_legacy_priority_field() {
        // Older models may still send "priority"; it must be tolerated, not required.
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store.clone());
        let result = tool
            .execute(serde_json::json!({
                "todos": [{"content": "Ship feature", "status": "pending", "priority": "high"}]
            }))
            .await;
        assert!(result.is_ok());
        assert_eq!(store.lock().await.todos().len(), 1);
    }

    #[tokio::test]
    async fn rejects_multiple_in_progress() {
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store);
        let result = tool
            .execute(serde_json::json!({
                "todos": [
                    {"content": "A", "status": "in_progress"},
                    {"content": "B", "status": "in_progress"}
                ]
            }))
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn clears_todos_on_empty_list() {
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store.clone());
        // Seed with a todo first.
        tool.execute(serde_json::json!({"todos": [
            {"content":"Build", "status":"in_progress"},
            {"content":"Review", "status":"pending"}
        ]}))
        .await
        .unwrap();
        let ToolOutput::Text(result) = tool
            .execute(serde_json::json!({"todos": []}))
            .await
            .unwrap()
        else {
            panic!("expected text output");
        };
        assert!(result.starts_with("Removed 2 open tasks\nBuild; Review\n"));
        assert!(result.ends_with("Todo list cleared."));
        assert!(store.lock().await.todos().is_empty());

        tool.execute(serde_json::json!({"todos": [{"content": "Build", "status": "completed"}]}))
            .await
            .unwrap();
        let ToolOutput::Text(result) = tool
            .execute(serde_json::json!({"todos": []}))
            .await
            .unwrap()
        else {
            panic!("expected text output");
        };
        assert_eq!(result, "Todo list cleared.");
    }

    #[tokio::test]
    async fn rejects_blank_content() {
        let store = std::sync::Arc::new(Mutex::new(crate::todo::TodoStore::new()));
        let tool = TodoWriteTool::new(store);
        let result = tool
            .execute(serde_json::json!({
                "todos": [{"content": "   ", "status": "pending"}]
            }))
            .await;
        assert!(result.is_err());
    }
}
