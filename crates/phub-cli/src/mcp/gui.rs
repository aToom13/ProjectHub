//! Private virtual GUI MCP handlers with consistent project and input validation.

use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::{
    ErrorData,
    model::{CallToolResult, ContentBlock},
};
use serde_json::json;

use super::{
    launch_host,
    params::{ClickParams, GuiFocusParams, GuiKeyParams, ProjectParams, TypeParams},
    pending_config, project_query, project_tool_result,
};
use crate::gui::{self, Session};

pub(super) async fn gui_enable(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        hub.enable_private_gui(&entry, |_| {})?;
        pending_config(&hub, &entry)
    })
    .await
}

pub(super) async fn gui_view(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        Session::open(&hub, &entry)?;
        let pid = launch_host(&["gui", "view", &entry.name])?;
        Ok(json!({"project": entry.name, "viewer_pid": pid}))
    })
    .await
}

pub(super) async fn gui_start(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        gui::start(&hub, &entry)?;
        Ok(json!({"project": entry.name, "running": true}))
    })
    .await
}

pub(super) async fn gui_stop(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        Session::open(&hub, &entry)?.stop()?;
        Ok(json!({"project": entry.name, "running": false}))
    })
    .await
}

pub(super) async fn gui_list_windows(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, |hub, entry| {
        Ok(json!({"windows": Session::open(&hub, &entry)?.windows()?}))
    })
    .await
}

pub(super) async fn gui_screenshot(args: ProjectParams) -> Result<CallToolResult, ErrorData> {
    project_tool_result(args.project, |hub, entry| {
        let png = Session::open(&hub, &entry)?.screenshot()?;
        Ok(CallToolResult::success(vec![ContentBlock::image(
            STANDARD.encode(png),
            "image/png",
        )]))
    })
    .await
}

pub(super) async fn gui_click(args: ClickParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        Session::open(&hub, &entry)?.click(args.x, args.y)?;
        Ok(json!({"project": entry.name, "x": args.x, "y": args.y}))
    })
    .await
}

pub(super) async fn gui_type(args: TypeParams) -> Result<CallToolResult, ErrorData> {
    validate_type_text(&args.text)?;
    project_query(args.project, move |hub, entry| {
        Session::open(&hub, &entry)?.type_text(&args.text)?;
        Ok(json!({"project": entry.name, "typed": true}))
    })
    .await
}

pub(super) async fn gui_press_key(args: GuiKeyParams) -> Result<CallToolResult, ErrorData> {
    validate_key_and_modifiers(&args.key, &args.modifiers)?;
    project_query(args.project, move |hub, entry| {
        Session::open(&hub, &entry)?.press_key(&args.key, &args.modifiers)?;
        Ok(json!({"project": entry.name, "key": args.key}))
    })
    .await
}

pub(super) async fn gui_focus_window(args: GuiFocusParams) -> Result<CallToolResult, ErrorData> {
    project_query(args.project, move |hub, entry| {
        Session::open(&hub, &entry)?.focus_window(args.window_id)?;
        Ok(json!({"project": entry.name, "window_id": args.window_id}))
    })
    .await
}

fn validate_type_text(text: &str) -> Result<(), ErrorData> {
    if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
        return Err(ErrorData::invalid_params(
            "Use 1–4096 bytes of text without control characters",
            None,
        ));
    }
    Ok(())
}

fn validate_key_and_modifiers(key: &str, modifiers: &[String]) -> Result<(), ErrorData> {
    if key.is_empty()
        || key.len() > 64
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(ErrorData::invalid_params(
            "Use an XKB key name such as Return or F5",
            None,
        ));
    }
    if modifiers.len() > 4
        || !modifiers
            .iter()
            .all(|value| matches!(value.as_str(), "ctrl" | "shift" | "alt" | "logo"))
    {
        return Err(ErrorData::invalid_params(
            "Use up to four modifiers from ctrl, shift, alt or logo",
            None,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rmcp::model::ErrorCode;

    use super::*;

    #[tokio::test]
    async fn gui_tools_reject_invalid_project_names_with_invalid_params() {
        let invalid_names = ["", "BAD", "-lead", "a/b", "has space"];
        for bad in invalid_names {
            for res in [
                gui_enable(ProjectParams {
                    project: bad.into(),
                })
                .await,
                gui_start(ProjectParams {
                    project: bad.into(),
                })
                .await,
                gui_stop(ProjectParams {
                    project: bad.into(),
                })
                .await,
                gui_view(ProjectParams {
                    project: bad.into(),
                })
                .await,
                gui_list_windows(ProjectParams {
                    project: bad.into(),
                })
                .await,
                gui_screenshot(ProjectParams {
                    project: bad.into(),
                })
                .await,
                gui_click(ClickParams {
                    project: bad.into(),
                    x: 0,
                    y: 0,
                })
                .await,
                gui_type(TypeParams {
                    project: bad.into(),
                    text: "hello".into(),
                })
                .await,
                gui_press_key(GuiKeyParams {
                    project: bad.into(),
                    key: "Return".into(),
                    modifiers: Vec::new(),
                })
                .await,
                gui_focus_window(GuiFocusParams {
                    project: bad.into(),
                    window_id: 1,
                })
                .await,
            ] {
                let err = res.expect_err("invalid project name must return Err");
                assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
            }
        }
    }

    #[tokio::test]
    async fn gui_type_and_press_key_reject_invalid_inputs_with_invalid_params() {
        let err = gui_type(TypeParams {
            project: "valid".into(),
            text: String::new(),
        })
        .await
        .expect_err("empty text must fail");
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);

        let err = gui_press_key(GuiKeyParams {
            project: "valid".into(),
            key: "bad-key!".into(),
            modifiers: Vec::new(),
        })
        .await
        .expect_err("invalid key must fail");
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);

        let err = gui_press_key(GuiKeyParams {
            project: "valid".into(),
            key: "Return".into(),
            modifiers: vec!["bogus".into()],
        })
        .await
        .expect_err("invalid modifier must fail");
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS);
    }
}
