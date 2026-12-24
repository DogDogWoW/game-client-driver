# Rust DriverV1 适配与运行时公开入口

`DriverV1` 必须提供 `info`、`state`、`tree`、`act`。实现可用能力时返回明确的状态、事件和动作证据，选配方法保留类型默认行为。业务领域读取和输入归适配器，传输、会话和动作登记归公共运行时。

| 扩展点 | 接口 |
| --- | --- |
| 身份和发现 | `identity`、`action_capabilities`、`instance_action_capabilities`、`ui_read_capabilities`、`event_kinds`、`instance_event_kinds`、`event_scenes`、`capability_supported`、`event_category`。 |
| 读取与采样 | `supports_state_sample_times`、`state_with_sample_times`、`tree_with_control_roles`、`tree_page`、`ui_read_children_page`、`ui_read`、`ui_read_entries`。 |
| 面板字段 | `panels`、`panel_field_scenes`、`panel_read`、`panel_read_slots`、`panel_sample`、`panel_known`、`panel_field_known`。 |
| 动作检查和停止 | `validate_action`、`action_log_target`、`action_ready`、`close_action`、`action_progress`、`guard_queued_actions`、`action_holds_input`、`targeted_control`、`control_scope`、`defer_action`、`request_action_stop`、`set_action_waker`。 |
| 动作/原生事件与回执 | `take_action_events`、`take_native_events`、`take_completed_action_events`、`poll_action`、`poll`、`poll_with_demand`、`action_completed`、`operation_log`。 |
| 事件投影和采集 | `event_filter_allowed`、`event_data_allowed`、`event_is_sample`、`source_interval_supported`。 |
| 领域扩展 | `extension`、`extension_for_api`、`extension_is_write`。使用 `info.extensions` 发布名称、版本和输入输出结构。 |

用 `DriverRuntime::start(driver)` 建立实例或用 `DriverRuntime::start_with_backend(driver, backendIdentity)` 同时声明后端身份。将已建立的异步流交给 `serve_connection`。Windows 的可选 `windows-pipe` 接入提供 `serve(endpoint,driver)`，Signal Garden 展示本机 TCP 接入。跨传输使用相同 Agent API，连接后核对后端和实例身份。
