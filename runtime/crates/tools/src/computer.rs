use async_trait::async_trait;
use serde_json::{json, Value};

pub use rivo_core::computer::{
    from_provider_action, validate_action, ComputerAction, ComputerError, MouseButton, Screenshot,
    UiNode, WindowInfo, MAX_SCREENSHOT_BYTES, MAX_TEXT_CHARS,
};

#[cfg(windows)]
mod windows_backend;
#[cfg(windows)]
pub use windows_backend::WindowsComputerBackend;

#[async_trait]
pub trait ComputerBackend: Send + Sync {
    async fn execute(&self, action: ComputerAction) -> Result<Value, ComputerError>;
}

#[derive(Debug, Default)]
pub struct UnavailableComputerBackend;
#[async_trait]
impl ComputerBackend for UnavailableComputerBackend {
    async fn execute(&self, _action: ComputerAction) -> Result<Value, ComputerError> {
        Err(ComputerError::Unsupported)
    }
}

#[derive(Debug, Default)]
pub struct MockComputerBackend {
    actions: std::sync::Mutex<Vec<ComputerAction>>,
}
impl MockComputerBackend {
    pub fn actions(&self) -> Vec<ComputerAction> {
        self.actions
            .lock()
            .expect("computer mock lock poisoned")
            .clone()
    }
}
#[async_trait]
impl ComputerBackend for MockComputerBackend {
    async fn execute(&self, action: ComputerAction) -> Result<Value, ComputerError> {
        validate_action(&action)?;
        self.actions
            .lock()
            .expect("computer mock lock poisoned")
            .push(action.clone());
        Ok(match action {
            ComputerAction::Screenshot { window_id } => json!(Screenshot {
                media_type: "image/png".into(),
                bytes_base64: "".into(),
                width: 1280,
                height: 720,
                window_id
            }),
            ComputerAction::ListWindows => json!([WindowInfo {
                id: "mock-window".into(),
                title: "Rivo test window".into(),
                process: "rivo-test".into(),
                process_id: 1,
                class_name: "mock".into(),
                sensitive: false,
                bounds: [0, 0, 1280, 720],
                foreground: true
            }]),
            ComputerAction::UiSnapshot { .. } => json!({"nodes": []}),
            _ => json!({"ok": true}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn mock_backend_records_and_returns_observation() {
        let backend = MockComputerBackend::default();
        let result = backend
            .execute(ComputerAction::Screenshot { window_id: None })
            .await
            .unwrap();
        assert_eq!(result["width"], 1280);
        assert_eq!(backend.actions().len(), 1);
    }
    #[test]
    fn validation_rejects_unbounded_input() {
        let action = ComputerAction::Type {
            text: "x".repeat(MAX_TEXT_CHARS + 1),
        };
        assert!(matches!(
            validate_action(&action),
            Err(ComputerError::Invalid(_))
        ));
    }

    #[test]
    fn provider_actions_normalize_to_backend_actions() {
        let action = from_provider_action(
            &json!({"action":"left_click_drag","start_x":1,"start_y":2,"end_x":3,"end_y":4}),
        )
        .unwrap();
        assert_eq!(
            action,
            ComputerAction::Drag {
                from_x: 1,
                from_y: 2,
                to_x: 3,
                to_y: 4
            }
        );
        let action = from_provider_action(&json!({"type":"type","text":"你好"})).unwrap();
        assert_eq!(
            action,
            ComputerAction::Type {
                text: "你好".into()
            }
        );
        assert_eq!(
            from_provider_action(&json!({"type":"move","x":9,"y":10})).unwrap(),
            ComputerAction::MouseMove { x: 9, y: 10 }
        );
        assert_eq!(
            from_provider_action(&json!({"type":"click","button":"right","x":9,"y":10})).unwrap(),
            ComputerAction::Click {
                x: 9,
                y: 10,
                button: MouseButton::Right
            }
        );
        assert_eq!(
            from_provider_action(&json!({"type":"double_click","coordinate":[11,12]})).unwrap(),
            ComputerAction::DoubleClick {
                x: 11,
                y: 12,
                button: MouseButton::Left
            }
        );
        assert_eq!(
            from_provider_action(&json!({
                "type":"left_click_drag",
                "start_coordinate":[1,2],
                "coordinate":[3,4]
            }))
            .unwrap(),
            ComputerAction::Drag {
                from_x: 1,
                from_y: 2,
                to_x: 3,
                to_y: 4
            }
        );
        assert_eq!(
            from_provider_action(&json!({"type":"scroll","coordinate":[11,12],"scroll_y":240}))
                .unwrap(),
            ComputerAction::Scroll {
                x: 11,
                y: 12,
                delta: -240
            }
        );
    }

    #[test]
    fn provider_scroll_converts_direction_and_preserves_explicit_delta() {
        for (scroll_y, delta) in [(240, -240), (-240, 240), (0, 0)] {
            assert_eq!(
                from_provider_action(&json!({"type":"scroll","x":800,"y":500,"scroll_y":scroll_y}))
                    .unwrap(),
                ComputerAction::Scroll {
                    x: 800,
                    y: 500,
                    delta
                }
            );
        }
        for delta in [240, -240, i32::MIN, i32::MAX] {
            assert_eq!(
                from_provider_action(
                    &json!({"type":"scroll","x":800,"y":500,"delta":delta,"scroll_y":240})
                )
                .unwrap(),
                ComputerAction::Scroll {
                    x: 800,
                    y: 500,
                    delta
                }
            );
        }
        for scroll_y in [json!(i32::MIN), json!(i64::MAX), json!("240")] {
            assert!(matches!(
                from_provider_action(&json!({"type":"scroll","x":800,"y":500,"scroll_y":scroll_y})),
                Err(ComputerError::Invalid(_))
            ));
        }
    }

    #[test]
    fn provider_scroll_requires_complete_valid_coordinates() {
        for fields in [
            json!({}),
            json!({"x":800}),
            json!({"y":500}),
            json!({"x":"800","y":500}),
            json!({"x":800,"y":500.5}),
            json!({"x":null,"y":500}),
            json!({"x":i64::MAX,"y":500}),
            json!({"x":800,"y":i64::MIN}),
            json!({"coordinate":null}),
            json!({"coordinate":{"0":800,"1":500}}),
            json!({"coordinate":[]}),
            json!({"coordinate":[800]}),
            json!({"coordinate":[800,500,1]}),
            json!({"coordinate":["800",500]}),
            json!({"coordinate":[800,i64::MAX]}),
            json!({"x":"800","y":500,"coordinate":[800,500]}),
            json!({"x":800,"coordinate":[800,500]}),
            json!({"x":800,"y":500,"coordinate":[800]}),
        ] {
            let mut action = fields;
            action["type"] = json!("scroll");
            action["delta"] = json!(-120);
            assert!(
                matches!(
                    from_provider_action(&action),
                    Err(ComputerError::Invalid(_))
                ),
                "invalid coordinates must be rejected: {action}"
            );
        }
        for fields in [
            json!({"x":0,"y":0}),
            json!({"coordinate":[0,0]}),
            json!({"x":0,"y":0,"coordinate":[800,500]}),
        ] {
            let mut action = fields;
            action["type"] = json!("scroll");
            action["delta"] = json!(-120);
            assert_eq!(
                from_provider_action(&action).unwrap(),
                ComputerAction::Scroll {
                    x: 0,
                    y: 0,
                    delta: -120
                }
            );
        }
    }
}
