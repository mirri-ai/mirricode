use super::*;
use crate::capability_gap::{ModelCapabilities, ProfileInfo};
use crate::context::ContextMessage;
use crate::context_memory::ContextMemory;
use crate::llm::LlmUsage;
use crate::message::{ContentPart, ImageUrlData, Message};
use crate::origin::PromptOrigin;
use crate::todo::{TodoItem, TodoStatus};
use crate::turn_flow::injection::tools_diff::{
    CATALOG_NAMES_PER_LINE, MCP_UNIFIED_FACADE_GUIDANCE, SELECT_TOOLS_GUIDANCE,
};

struct StaticInjector {
    text: Option<String>,
}

impl Injector for StaticInjector {
    fn inject(&self, _memory: &ContextMemory) -> Option<String> {
        self.text.clone()
    }
}

#[test]
fn should_not_append_reminders_when_manager_has_no_injectors() {
    let manager = InjectionManager::new();
    let mut memory = ContextMemory::new();
    manager.inject(&mut memory);
    assert!(memory.history().is_empty());
}

#[test]
fn should_append_reminder_when_injector_returns_some_text() {
    let mut manager = InjectionManager::new();
    manager.add(Box::new(StaticInjector {
        text: Some("Remember to be concise.".to_string()),
    }));
    let mut memory = ContextMemory::new();
    manager.inject(&mut memory);
    assert!(!memory.history().is_empty());
}

#[test]
fn should_not_append_reminder_when_injector_returns_none() {
    let mut manager = InjectionManager::new();
    manager.add(Box::new(StaticInjector { text: None }));
    let mut memory = ContextMemory::new();
    manager.inject(&mut memory);
    assert!(memory.history().is_empty());
}

#[test]
fn should_append_reminders_in_registration_order_when_multiple_injectors_return_some() {
    let mut manager = InjectionManager::new();
    manager.add(Box::new(StaticInjector {
        text: Some("First reminder".to_string()),
    }));
    manager.add(Box::new(StaticInjector { text: None }));
    manager.add(Box::new(StaticInjector {
        text: Some("Third reminder".to_string()),
    }));
    let mut memory = ContextMemory::new();
    manager.inject(&mut memory);
    // Two reminders should be in history (the None one is skipped).
    let count = memory
        .history()
        .iter()
        .filter(|m| m.origin == Some(crate::origin::PromptOrigin::Injection))
        .count();
    assert_eq!(count, 2);
}

// -----------------------------------------------------------------------
// CapabilityGapInjector
// -----------------------------------------------------------------------

fn image_part(url: &str) -> ContentPart {
    ContentPart::ImageUrl {
        image_url: ImageUrlData {
            url: url.into(),
            detail: None,
            id: None,
        },
        detail: None,
    }
}

/// A profile whose model is known to support image input.
fn vision_profile() -> ProfileInfo {
    ProfileInfo {
        name: "vision-agent".into(),
        default_model: "gpt-4-vision".into(),
        model_capabilities: ModelCapabilities {
            image_in: true,
            ..Default::default()
        },
    }
}

fn image_gap_injector() -> CapabilityGapInjector {
    CapabilityGapInjector::new(
        ModelCapabilities {
            image_in: false,
            video_in: true,
            audio_in: true,
            tool_use: true,
            thinking: true,
        },
        vec![vision_profile()],
        vec![],
    )
}

#[test]
fn should_inject_hint_when_last_user_message_contains_modality_current_model_lacks() {
    // Given a model without image input and a user message containing an image
    let injector = image_gap_injector();
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![image_part("https://example.com/img.png")],
        PromptOrigin::User,
    );

    // When injecting
    let hint = injector.inject(&memory);

    // Then a hint naming the vision profile is produced
    let hint = hint.expect("hint should be Some");
    assert!(hint.contains("image"));
    assert!(hint.contains("vision-agent"));
    assert!(hint.contains("dispatch a subagent"));
}

#[test]
fn should_not_inject_when_model_supports_all_modalities_in_last_user_message() {
    // Given a model with image input and a user message containing an image
    let injector = CapabilityGapInjector::new(
        ModelCapabilities {
            image_in: true,
            ..Default::default()
        },
        vec![vision_profile()],
        vec![],
    );
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![image_part("https://example.com/img.png")],
        PromptOrigin::User,
    );

    // When injecting
    let hint = injector.inject(&memory);

    // Then no hint is produced (no gap)
    assert!(hint.is_none());
}

#[test]
fn should_not_inject_when_no_catalog_model_covers_the_gap() {
    // Given an image gap, no covering profile, and a non-empty catalog
    // snapshot whose models do not support images either
    let injector = CapabilityGapInjector::new(
        ModelCapabilities {
            image_in: false,
            ..Default::default()
        },
        vec![ProfileInfo {
            name: "text-agent".into(),
            default_model: "gpt-4".into(),
            model_capabilities: ModelCapabilities::default(),
        }],
        vec![ModelCapabilities::default()],
    );
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![image_part("https://example.com/img.png")],
        PromptOrigin::User,
    );

    // When injecting
    let hint = injector.inject(&memory);

    // Then no hint is produced (feasibility verified: dispatch would be futile)
    assert!(hint.is_none());
}

#[test]
fn should_inject_when_catalog_snapshot_is_empty_despite_no_covering_profile() {
    // Given an image gap, no covering profile, and an empty catalog snapshot
    // (standalone flow — feasibility cannot be verified)
    let injector = CapabilityGapInjector::new(
        ModelCapabilities {
            image_in: false,
            ..Default::default()
        },
        vec![ProfileInfo {
            name: "text-agent".into(),
            default_model: "gpt-4".into(),
            model_capabilities: ModelCapabilities::default(),
        }],
        vec![],
    );
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![image_part("https://example.com/img.png")],
        PromptOrigin::User,
    );

    // When injecting
    let hint = injector.inject(&memory);

    // Then a hint is still produced (empty catalog is permissive, TS parity)
    assert!(hint.is_some());
}

#[test]
fn should_not_inject_when_history_has_no_user_message() {
    // Given a model with an image gap but a history with no user message
    let injector = image_gap_injector();
    let mut memory = ContextMemory::new();
    memory.append_message(ContextMessage::from_message(Message::assistant("Hello")));

    // When injecting
    let hint = injector.inject(&memory);

    // Then no hint is produced
    assert!(hint.is_none());
}

#[test]
fn should_not_reinject_when_same_hint_already_injected_after_last_user_message() {
    // Given the hint was already injected after the last user message
    let injector = image_gap_injector();
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![image_part("https://example.com/img.png")],
        PromptOrigin::User,
    );
    let hint = injector
        .inject(&memory)
        .expect("first injection should fire");
    memory.append_system_reminder(hint);

    // When injecting again on a later step
    let second = injector.inject(&memory);

    // Then no duplicate hint is produced
    assert!(second.is_none());
}

#[test]
fn should_reinject_when_new_user_message_arrives_after_previous_hint() {
    // Given a previous hint was injected for the first user message
    let injector = image_gap_injector();
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![image_part("https://example.com/one.png")],
        PromptOrigin::User,
    );
    let hint = injector
        .inject(&memory)
        .expect("first injection should fire");
    memory.append_system_reminder(hint);

    // When a new user message with the same modality arrives
    memory.append_user_message(
        vec![image_part("https://example.com/two.png")],
        PromptOrigin::User,
    );

    // Then a fresh hint is produced for the new prompt
    let second = injector
        .inject(&memory)
        .expect("second injection should fire");
    assert!(second.contains("vision-agent"));
}

#[test]
fn should_append_capability_gap_hint_via_manager_when_injector_registered() {
    // Given a manager with the capability gap injector registered and an
    // image-bearing user message in memory
    let mut manager = InjectionManager::new();
    manager.add(Box::new(image_gap_injector()));
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![image_part("https://example.com/img.png")],
        PromptOrigin::User,
    );

    // When the manager injects
    manager.inject(&mut memory);

    // Then an injection-origin reminder naming the vision profile is appended
    let injected: Vec<String> = memory
        .history()
        .iter()
        .filter(|m| m.origin == Some(PromptOrigin::Injection))
        .map(|m| m.message.text_content())
        .collect();
    assert_eq!(injected.len(), 1);
    assert!(injected[0].contains("vision-agent"));
}

/// Compile-time requirement: `CapabilityGapInjector` must satisfy the
/// `Injector` trait's `Send + Sync` bounds when boxed.
#[test]
fn should_be_usable_as_boxed_injector_when_constructed() {
    // Given a capability gap injector boxed as a dyn Injector
    let injector: Box<dyn Injector> = Box::new(image_gap_injector());

    // When it is run against an empty memory
    let memory = ContextMemory::new();
    let hint = injector.inject(&memory);

    // Then it behaves like any injector (no user message -> no hint)
    assert!(hint.is_none());
}

// -----------------------------------------------------------------------
// InjectionManager::add_shared
// -----------------------------------------------------------------------

#[test]
fn should_append_reminder_when_shared_injector_is_added() {
    // Given a manager with a shared injector
    let mut manager = InjectionManager::new();
    manager.add_shared(Arc::new(StaticInjector {
        text: Some("Shared reminder".to_string()),
    }));
    let mut memory = ContextMemory::new();

    // When the manager injects
    manager.inject(&mut memory);

    // Then the shared injector's reminder is appended
    assert!(!memory.history().is_empty());
}

// -----------------------------------------------------------------------
// PermissionModeInjector
// -----------------------------------------------------------------------

#[test]
fn should_inject_auto_mode_reminder_when_mode_is_auto() {
    let pm = Arc::new(PermissionManager::new(PermissionMode::Auto, Vec::new()));
    let injector = PermissionModeInjector::new(pm);
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(result.unwrap().contains("Auto permission mode is active"));
}

#[test]
fn should_not_inject_when_mode_is_not_auto() {
    let pm = Arc::new(PermissionManager::new(PermissionMode::Manual, Vec::new()));
    let injector = PermissionModeInjector::new(pm);
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_none());
}

#[test]
fn should_not_re_inject_reminder_when_it_was_already_injected() {
    let pm = Arc::new(PermissionManager::new(PermissionMode::Auto, Vec::new()));
    let injector = PermissionModeInjector::new(pm);
    let memory = ContextMemory::new();

    let first = injector.inject(&memory);
    assert!(first.is_some());

    let second = injector.inject(&memory);
    assert!(second.is_none());
}

// -----------------------------------------------------------------------
// PlanModeInjector
// -----------------------------------------------------------------------

#[test]
fn should_inject_full_reminder_when_plan_mode_is_activated() {
    let pm = Arc::new(PlanManager::new());
    pm.enter("Step 1".to_string()).unwrap();
    let injector = PlanModeInjector::new(pm);
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(result.unwrap().contains("Plan mode is active"));
}

#[test]
fn should_inject_exit_reminder_when_plan_mode_is_deactivated() {
    let pm = Arc::new(PlanManager::new());
    pm.enter("Step 1".to_string()).unwrap();
    let injector = PlanModeInjector::new(pm.clone());
    let memory = ContextMemory::new();

    // First call — enter transition.
    let _ = injector.inject(&memory).expect("enter should inject");

    // Exit plan mode.
    pm.exit();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(result.unwrap().contains("Plan mode is no longer active"));
}

#[test]
fn should_inject_sparse_reminder_when_two_assistant_turns_have_passed() {
    let pm = Arc::new(PlanManager::new());
    pm.enter("Step 1".to_string()).unwrap();
    let injector = PlanModeInjector::new(pm);
    let mut memory = ContextMemory::new();

    // First call — enter transition, injects full reminder. We append it
    // to memory so the injector can find it when counting turns.
    let enter = injector.inject(&memory).expect("enter should inject");
    memory.append_system_reminder(enter);

    // Add 2 assistant turns after the enter reminder.
    memory.append_message(ContextMessage::from_message(Message::assistant("turn 1")));
    memory.append_message(ContextMessage::from_message(Message::assistant("turn 2")));

    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(result.unwrap().contains("Plan mode still active"));
}

#[test]
fn should_inject_full_reminder_on_first_activation_when_plan_mode_becomes_active() {
    // This test verifies that a fresh injector (was_active = false) with
    // plan mode active produces the full enter reminder. The memory has
    // 5 assistant turns but no prior plan-mode injection, so the enter
    // transition fires.
    let pm = Arc::new(PlanManager::new());
    pm.enter("Step 1".to_string()).unwrap();
    let injector = PlanModeInjector::new(pm);
    let mut memory = ContextMemory::new();

    memory.append_system_reminder("Plan mode is active. Full reminder.".to_string());
    for i in 1..=5 {
        memory.append_message(ContextMessage::from_message(Message::assistant(format!(
            "turn {i}"
        ))));
    }

    let result = injector.inject(&memory);
    // The injector will first do the enter transition (was_active was false).
    assert!(result.is_some());
    assert!(result.unwrap().contains("Plan mode is active"));
}

#[test]
fn should_inject_full_refresh_after_5_turns_when_already_active() {
    let pm = Arc::new(PlanManager::new());
    pm.enter("Step 1".to_string()).unwrap();
    let injector = PlanModeInjector::new(pm);
    let mut memory = ContextMemory::new();

    // Simulate that the enter transition already happened (was_active = true).
    // We do this by calling inject once (enter transition), then building
    // a memory with the enter reminder + 5 assistant turns.
    let _ = injector.inject(&memory); // Enter transition
    memory.append_system_reminder("Plan mode is active. Full reminder.".to_string());
    for i in 1..=5 {
        memory.append_message(ContextMessage::from_message(Message::assistant(format!(
            "turn {i}"
        ))));
    }

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("Plan mode is active"));
    assert!(!text.contains("still active")); // full, not sparse
}

#[test]
fn should_not_inject_when_plan_mode_is_inactive_and_was_never_active() {
    let pm = Arc::new(PlanManager::new());
    let injector = PlanModeInjector::new(pm);
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_none());
}

// -----------------------------------------------------------------------
// GoalInjector
// -----------------------------------------------------------------------

#[test]
fn should_inject_active_goal_reminder_when_goal_exists() {
    let gm = Arc::new(GoalManager::new());
    gm.create(
        "Refactor the module".to_string(),
        Some("All tests pass".to_string()),
    )
    .unwrap();
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "do the work".into(),
        }],
        PromptOrigin::User,
    );

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("You are working under an active goal"));
    assert!(text.contains("Refactor the module"));
    assert!(text.contains("All tests pass"));
}

#[test]
fn should_not_inject_when_no_goal() {
    let gm = Arc::new(GoalManager::new());
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "hello".into(),
        }],
        PromptOrigin::User,
    );

    let result = injector.inject(&memory);
    assert!(result.is_none());
}

#[test]
fn should_not_re_inject_when_already_injected_after_last_user_message() {
    let gm = Arc::new(GoalManager::new());
    gm.create("Some goal".to_string(), None).unwrap();
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "do it".into(),
        }],
        PromptOrigin::User,
    );

    // First injection.
    let first = injector.inject(&memory).expect("first should inject");
    memory.append_system_reminder(first);

    // Second call — should skip (already injected after last user message).
    let second = injector.inject(&memory);
    assert!(second.is_none());
}

#[test]
fn should_inject_blocked_note_when_goal_is_blocked() {
    let gm = Arc::new(GoalManager::new());
    gm.create("Blocked goal".to_string(), None).unwrap();
    gm.update(GoalStatus::Blocked);
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "hello".into(),
        }],
        PromptOrigin::User,
    );

    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(
        result
            .unwrap()
            .contains("There is a goal, currently blocked")
    );
}

#[test]
fn should_inject_paused_note_when_goal_is_paused() {
    let gm = Arc::new(GoalManager::new());
    gm.create("Paused goal".to_string(), None).unwrap();
    gm.update(GoalStatus::Paused);
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "hello".into(),
        }],
        PromptOrigin::User,
    );

    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(
        result
            .unwrap()
            .contains("There is a goal, currently paused")
    );
}

#[test]
fn should_include_budget_line_when_goal_has_turn_budget() {
    let gm = Arc::new(GoalManager::new());
    gm.create("Test objective".into(), Some("Done when tests pass".into()))
        .unwrap();
    gm.set_budget(GoalBudget {
        turns: Some(10),
        tokens: None,
        wall_clock_ms: None,
    });
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "do the work".into(),
        }],
        PromptOrigin::User,
    );

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("Budgets: turns"));
    assert!(text.contains("remaining"));
}

#[test]
fn should_show_nearing_budget_guidance_when_usage_exceeds_75_percent() {
    let gm = Arc::new(GoalManager::new());
    gm.create("Test objective".into(), Some("Done when tests pass".into()))
        .unwrap();
    gm.set_budget(GoalBudget {
        turns: Some(10),
        tokens: None,
        wall_clock_ms: None,
    });
    // Record 8 steps — 8/10 = 80% > 75%.
    for _ in 0..8 {
        let _ = gm.record_step_usage(LlmUsage {
            input_tokens: 100,
            output_tokens: 50,
            ..Default::default()
        });
    }
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "do the work".into(),
        }],
        PromptOrigin::User,
    );

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("nearing a budget"));
}

#[test]
fn should_show_within_budget_guidance_when_usage_below_75_percent() {
    let gm = Arc::new(GoalManager::new());
    gm.create("Test objective".into(), Some("Done when tests pass".into()))
        .unwrap();
    gm.set_budget(GoalBudget {
        turns: Some(100),
        tokens: None,
        wall_clock_ms: None,
    });
    // Record 1 step — 1/100 = 1% < 75%.
    let _ = gm.record_step_usage(LlmUsage {
        input_tokens: 100,
        output_tokens: 50,
        ..Default::default()
    });
    let injector = GoalInjector::new(gm);
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "do the work".into(),
        }],
        PromptOrigin::User,
    );

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("within budget"));
}

// -----------------------------------------------------------------------
// TodoListReminderInjector
// -----------------------------------------------------------------------

#[test]
fn should_inject_reminder_when_todo_list_not_updated_for_10_plus_turns() {
    let todo = Arc::new(TodoList::new());
    let injector = TodoListReminderInjector::new(todo).with_tool_gate(Arc::new(|| true));
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "work".into(),
        }],
        PromptOrigin::User,
    );
    for i in 1..=10 {
        memory.append_message(ContextMessage::from_message(Message::assistant(format!(
            "turn {i}"
        ))));
    }

    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(
        result
            .unwrap()
            .contains("The TodoList tool has not been updated recently")
    );
}

#[test]
fn should_inject_when_todo_list_was_called_exactly_10_turns_ago() {
    // TodoList write at turn 5 out of 15. Turns since last write = 10
    // (turns 6 through 15). Turns since last reminder = 15 (no prior
    // reminder). Both meet the threshold (>= 10), so it should inject.
    let todo = Arc::new(TodoList::new());
    let injector = TodoListReminderInjector::new(todo).with_tool_gate(Arc::new(|| true));
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "work".into(),
        }],
        PromptOrigin::User,
    );
    for i in 1..=15 {
        let mut msg = Message::assistant(format!("turn {i}"));
        if i == 5 {
            msg.tool_calls.push(crate::message::ToolCall {
                id: "call-1".into(),
                call_type: "function".into(),
                function: crate::message::ToolCallFunction {
                    name: "TodoList".into(),
                    arguments: r#"{"todos": [{"title": "task", "status": "pending"}]}"#.into(),
                },
            });
        }
        memory.append_message(ContextMessage::from_message(msg));
    }

    let result = injector.inject(&memory);
    assert!(result.is_some());
}

#[test]
fn should_not_inject_when_todo_list_updated_within_threshold() {
    let todo = Arc::new(TodoList::new());
    let injector = TodoListReminderInjector::new(todo).with_tool_gate(Arc::new(|| true));
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "work".into(),
        }],
        PromptOrigin::User,
    );
    // 12 turns, TodoList write at turn 10 (only 2 turns since last write).
    for i in 1..=12 {
        let mut msg = Message::assistant(format!("turn {i}"));
        if i == 10 {
            msg.tool_calls.push(crate::message::ToolCall {
                id: "call-1".into(),
                call_type: "function".into(),
                function: crate::message::ToolCallFunction {
                    name: "TodoList".into(),
                    arguments: r#"{"todos": [{"title": "task", "status": "pending"}]}"#.into(),
                },
            });
        }
        memory.append_message(ContextMessage::from_message(msg));
    }

    let result = injector.inject(&memory);
    assert!(result.is_none());
}

#[test]
fn should_not_inject_when_reminder_was_recently_injected() {
    let todo = Arc::new(TodoList::new());
    let injector = TodoListReminderInjector::new(todo).with_tool_gate(Arc::new(|| true));
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "work".into(),
        }],
        PromptOrigin::User,
    );
    // 5 assistant turns, then a reminder, then 5 more.
    for i in 1..=5 {
        memory.append_message(ContextMessage::from_message(Message::assistant(format!(
            "turn {i}"
        ))));
    }
    memory.append_system_reminder(
        "The TodoList tool has not been updated recently. Reminder.".to_string(),
    );
    for i in 6..=10 {
        memory.append_message(ContextMessage::from_message(Message::assistant(format!(
            "turn {i}"
        ))));
    }

    let result = injector.inject(&memory);
    // turns_since_last_reminder = 5 (only 5 assistant turns after the reminder),
    // which is < 10.
    assert!(result.is_none());
}

// US4.2 inject-time gate tests.

/// History builder that meets the 10/10 thresholds: one user message plus 10
/// assistant turns with no TodoList write and no prior reminder.
fn reminder_ready_memory() -> ContextMemory {
    let mut memory = ContextMemory::new();
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "work".into(),
        }],
        PromptOrigin::User,
    );
    for i in 1..=10 {
        memory.append_message(ContextMessage::from_message(Message::assistant(format!(
            "turn {i}"
        ))));
    }
    memory
}

#[test]
fn should_not_inject_a_reminder_when_the_todo_tool_gate_is_closed() {
    // Given history that meets the 10/10 thresholds and a non-empty list
    let todo = Arc::new(TodoList::new());
    todo.set(vec![TodoItem {
        title: "task".into(),
        status: TodoStatus::Pending,
    }]);
    // When the injector's tool gate returns false (TodoList not on the
    // agent's active tool face)
    let injector = TodoListReminderInjector::new(todo).with_tool_gate(Arc::new(|| false));
    let memory = reminder_ready_memory();

    // Then inject() returns None
    let result = injector.inject(&memory);
    assert!(result.is_none());
}

#[test]
fn should_inject_a_reminder_when_the_gate_is_open_and_thresholds_are_met() {
    // Given history that meets the 10/10 thresholds
    let todo = Arc::new(TodoList::new());
    todo.set(vec![TodoItem {
        title: "task".into(),
        status: TodoStatus::Pending,
    }]);
    // When the injector's tool gate returns true (TodoList on the active face)
    let injector = TodoListReminderInjector::new(todo).with_tool_gate(Arc::new(|| true));
    let memory = reminder_ready_memory();

    // Then a reminder is injected
    let result = injector.inject(&memory);
    assert!(result.is_some());
    assert!(
        result
            .unwrap()
            .contains("The TodoList tool has not been updated recently")
    );
}

#[test]
fn should_not_inject_when_the_gate_is_unset_regardless_of_thresholds() {
    // Given history that meets the 10/10 thresholds and a non-empty list
    let todo = Arc::new(TodoList::new());
    todo.set(vec![TodoItem {
        title: "task".into(),
        status: TodoStatus::Pending,
    }]);
    // When no tool gate is wired (the subagent-host path: tool face unknown)
    let injector = TodoListReminderInjector::new(todo);
    let memory = reminder_ready_memory();

    // Then inject() returns None — the injector is inert
    let result = injector.inject(&memory);
    assert!(result.is_none());
}

// -----------------------------------------------------------------------
// ToolsDiffInjector
// -----------------------------------------------------------------------

/// Build an injector for a caller with no resident tier — the announcement's
/// original shape (snapshot + catalog + disclosure).
fn tools_diff(
    current_tools: Vec<String>,
    catalog: Vec<(String, Vec<String>)>,
    disclosure_enabled: bool,
) -> ToolsDiffInjector {
    ToolsDiffInjector::new(
        current_tools,
        catalog,
        Vec::new(),
        std::collections::HashSet::new(),
        disclosure_enabled,
        false,
    )
}

#[test]
fn should_announce_added_tools_when_tools_are_added_to_turn() {
    let injector = ToolsDiffInjector::new(
        vec!["Read".into(), "Write".into()],
        Vec::new(),
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("<tools_added>"));
    assert!(text.contains("Read"));
    assert!(text.contains("Write"));
}

#[test]
fn should_preserve_current_tool_order_verbatim_when_announcing_added_tools() {
    let injector = ToolsDiffInjector::new(
        vec!["Bash".into(), "Grep".into(), "Read".into(), "Write".into()],
        Vec::new(),
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    let added_block = text.split("<tools_added>\n").nth(1).unwrap();
    let added_block = &added_block[..added_block.find("</tools_added>").unwrap()];
    assert_eq!(added_block, "Bash\nGrep\nRead\nWrite\n");
}

#[test]
fn should_announce_removed_tools_when_tools_are_removed_from_turn() {
    // History has an announcement of Read and Write, current has only Read.
    let injector = tools_diff(vec!["Read".into()], Vec::new(), true);
    let mut memory = ContextMemory::new();
    memory.append_system_reminder("<tools_added>\nRead\nWrite\n</tools_added>".to_string());

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("<tools_removed>"));
    assert!(text.contains("Write"));
}

#[test]
fn should_not_announce_when_no_changes() {
    // History has an announcement of Read and Write, current has both.
    let injector = ToolsDiffInjector::new(
        vec!["Read".into(), "Write".into()],
        Vec::new(),
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    memory.append_system_reminder("<tools_added>\nRead\nWrite\n</tools_added>".to_string());

    let result = injector.inject(&memory);
    assert!(result.is_none());
}

#[test]
fn should_fold_previous_announcements_when_history_contains_announcements() {
    // History: first adds Read, then removes Read, then adds Write.
    // Current: Read, Write.
    // After folding: announced = {Write} (Read was added then removed).
    // Current = {Read, Write}.
    // Added: Read (not in announced). Removed: none.
    let injector = ToolsDiffInjector::new(
        vec!["Read".into(), "Write".into()],
        Vec::new(),
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    memory.append_system_reminder("<tools_added>\nRead\n</tools_added>".to_string());
    memory.append_system_reminder("<tools_removed>\nRead\n</tools_removed>".to_string());
    memory.append_system_reminder("<tools_added>\nWrite\n</tools_added>".to_string());

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("<tools_added>"));
    assert!(text.contains("Read"));
    assert!(!text.contains("<tools_removed>"));
}

#[test]
fn should_fold_tools_added_when_origin_is_system_trigger() {
    // A SystemTrigger-origin message announces tool_a and tool_b as added.
    // Current enabled tools are tool_a and tool_c.
    // After folding: announced = {tool_a, tool_b}, current = {tool_a, tool_c}.
    // Added: tool_c (in current, not announced). Removed: tool_b (announced,
    // not current).
    let injector = ToolsDiffInjector::new(
        vec!["tool_a".into(), "tool_c".into()],
        Vec::new(),
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();

    // A real user message so the memory is not empty.
    memory.append_user_message(
        vec![ContentPart::Text {
            text: "hello".into(),
        }],
        PromptOrigin::User,
    );

    // Append a SystemTrigger-origin message with tool announcements.
    let msg = ContextMessage {
            message: Message {
                role: Role::User,
                name: None,
                content: vec![ContentPart::Text {
                    text: "<system-reminder>\n<tools_added>\ntool_a\ntool_b\n</tools_added>\n</system-reminder>"
                        .to_string(),
                }],
                tool_calls: Vec::new(),
                tool_call_id: None,
                partial: false,
            },
            origin: Some(PromptOrigin::SystemTrigger),
            is_error: false,
            note: None,
            with_skills: None,
            entry_seq: 0,
        };
    memory.append_message(msg);

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    // tool_c is in current but not in announced → added.
    assert!(text.contains("<tools_added>"));
    assert!(text.contains("tool_c"));
    // tool_b was announced but is not in current → removed.
    assert!(text.contains("<tools_removed>"));
    assert!(text.contains("tool_b"));
    // tool_a was announced and is in current → no announcement.
    assert!(!text.contains("tool_a\n"));
}

// Given progressive disclosure is disabled, when a tools_added announcement is injected,
// then the select_tools instruction tail is omitted
#[test]
fn should_omit_select_tools_tail_when_disclosure_is_disabled() {
    let injector = tools_diff(vec!["Read".into()], Vec::new(), false);
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    // The added-tools list is still announced…
    assert!(text.contains("<tools_added>"));
    assert!(text.contains("Read"));
    // …but the select_tools guidance tail is not: with disclosure disabled
    // select_tools is not configured for the agent, so pointing the model at
    // it would contradict the tool registry state (tool-calling ADR-3).
    assert!(!text.contains("Use the select_tools tool"));
}

// Given progressive disclosure is enabled, when a tools_added announcement is injected,
// then the select_tools instruction tail is kept verbatim
#[test]
fn should_keep_select_tools_tail_when_disclosure_is_enabled() {
    let injector = tools_diff(vec!["Read".into()], Vec::new(), true);
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("<tools_added>"));
    assert!(text.contains(
        "Use the select_tools tool with exact names to load full tool definitions before calling them. Names listed as removed are no longer loadable — do not select them. Fold all announcements in this conversation in order to get the current list."
    ));
}

#[test]
fn should_use_facade_guidance_tail_when_unified_facade_is_enabled() {
    let injector = ToolsDiffInjector::new(
        vec!["jira_get_issue".into()],
        Vec::new(),
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        true,
    );
    let text = injector
        .inject(&ContextMemory::new())
        .expect("announcement");
    assert!(text.contains(MCP_UNIFIED_FACADE_GUIDANCE));
    assert!(!text.contains("Use the select_tools tool"));
}

// Given a tools snapshot carrying an MCP glob pattern alongside real tool
// names, when the first announcement is injected, then the pattern is not
// announced as a tool (it is a whitelist directive, not a callable name)
#[test]
fn should_not_announce_glob_patterns_as_tools() {
    let injector = ToolsDiffInjector::new(
        vec!["Read".into(), "Write".into(), "mcp__*".into()],
        Vec::new(),
        Vec::new(),
        std::collections::HashSet::new(),
        false,
        false,
    );
    let memory = ContextMemory::new();

    let result = injector.inject(&memory);
    assert!(result.is_some());
    let text = result.unwrap();
    assert!(text.contains("Read"));
    assert!(text.contains("Write"));
    assert!(!text.contains("mcp__*"));
}

// -----------------------------------------------------------------------
// ToolsDiffInjector — bucketed catalog (US6.2)
// -----------------------------------------------------------------------

/// Build `count` MCP-qualified tool names for one server, lexicographically
/// ordered so the catalog's own sort and these fixtures agree.
fn mcp_names(server: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("mcp__{server}__tool_{index:03}"))
        .collect()
}

/// The catalog block's lines, without the tag wrapper.
fn catalog_lines(text: &str) -> Vec<&str> {
    match text.split_once("<tools_catalog>\n") {
        Some((_, rest)) => rest
            .split_once("</tools_catalog>")
            .expect("catalog block is closed")
            .0
            .lines()
            .collect(),
        None => Vec::new(),
    }
}

/// Given two servers — one with 100 deferred tools, one with 3 — and an empty
/// history,
/// When the first announcement is injected,
/// Then the catalog is one block of exactly one line per server, the 100-tool
/// server lists only its first [`CATALOG_NAMES_PER_LINE`] names behind an
/// `… (100 tools)` note, and the whole announcement stays inside a per-server
/// byte budget — the catalog is priced by servers, not by tools.
#[test]
fn should_emit_one_bucketed_line_per_server_with_tool_names_truncated_at_twenty() {
    let jira = mcp_names("jira", 100);
    let slack = mcp_names("slack", 3);
    let mut snapshot = jira.clone();
    snapshot.extend(slack.iter().cloned());
    let injector = ToolsDiffInjector::new(
        snapshot,
        vec![
            ("jira".into(), jira.clone()),
            ("slack".into(), slack.clone()),
        ],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );

    let text = injector
        .inject(&ContextMemory::new())
        .expect("a first turn with deferred tools announces them");

    // ① Exactly one catalog block, one line per server, in catalog order.
    let lines = catalog_lines(&text);
    assert_eq!(
        lines.len(),
        2,
        "one catalog line per server, not per tool: {text}"
    );
    assert_eq!(
        lines[0],
        format!(
            "jira: {} … (100 tools)",
            jira[..CATALOG_NAMES_PER_LINE].join(", ")
        ),
        "the 100-tool server lists its first 20 names and its total"
    );
    assert_eq!(
        lines[1],
        format!("slack: {}", slack.join(", ")),
        "a small server lists every name and carries no note"
    );

    // ② The whole announcement is two lines' worth of bytes plus the fixed
    // furniture and guidance — the budget is per server, so the 100th tool
    // costs the same as the 21st.
    let budget = CATALOG_BLOCK_FURNITURE
        + "jira: ".len()
        + names_bytes(&jira[..CATALOG_NAMES_PER_LINE])
        + " … (100 tools)\n".len()
        + "slack: ".len()
        + names_bytes(&slack)
        + "\n".len()
        + "\n\n".len()
        + SELECT_TOOLS_GUIDANCE.len();
    assert!(
        text.len() <= budget,
        "announcement must not grow with the tool count: {} bytes for {} tools, budget {budget} — {text}",
        text.len(),
        100 + 3,
    );

    // ③ No tool contract text rides along: names only.
    assert!(
        !text.contains("description") && !text.contains("\"type\""),
        "the catalog names tools, it does not describe them: {text}"
    );
}

/// Bytes a name list occupies once joined: names plus one `, ` per join.
fn names_bytes(names: &[String]) -> usize {
    names.iter().map(String::len).sum::<usize>() + 2 * names.len().saturating_sub(1)
}

/// The catalog block's fixed bytes: the opening tag and its newline.
const CATALOG_BLOCK_FURNITURE: usize = "<tools_catalog>\n</tools_catalog>\n".len();
/// Given a server with 3 tools and one with 100,
/// When each is announced on its own,
/// Then both catalog blocks are one line and the 100-tool line lists exactly
/// the cap — the line's width is the cap, not the tool count.
#[test]
fn should_cap_each_catalog_line_at_the_per_line_name_budget() {
    let small = mcp_names("slack", 3);
    let large = mcp_names("jira", 100);
    let small_text = tools_diff(small.clone(), vec![("slack".into(), small.clone())], true)
        .inject(&ContextMemory::new())
        .expect("announcement");
    let large_text = tools_diff(large.clone(), vec![("jira".into(), large)], true)
        .inject(&ContextMemory::new())
        .expect("announcement");

    assert_eq!(catalog_lines(&small_text).len(), 1);
    let large_lines = catalog_lines(&large_text);
    assert_eq!(large_lines.len(), 1, "still one line: {large_text}");
    assert_eq!(
        large_lines[0].matches(", ").count() + 1,
        CATALOG_NAMES_PER_LINE,
        "exactly the cap is listed: {}",
        large_lines[0]
    );
    assert!(large_lines[0].ends_with("… (100 tools)"));
}

/// Given the first turn already published a server's line,
/// When the next turn's bucket is unchanged,
/// Then nothing is announced — a catalog line is drawn once, not once a turn.
#[test]
fn should_not_repeat_the_catalog_when_the_buckets_are_unchanged() {
    let jira = mcp_names("jira", 2);
    let injector = tools_diff(jira.clone(), vec![("jira".into(), jira)], true);
    let mut memory = ContextMemory::new();
    let first = injector
        .inject(&memory)
        .expect("the first turn announces the catalog");
    memory.append_system_reminder(first);

    assert!(
        injector.inject(&memory).is_none(),
        "an unchanged catalog is not re-announced"
    );
}

/// Given a server the first turn published,
/// When one more tool appears on it,
/// Then the new tool is named in `<tools_added>` and the line is not redrawn —
/// the model already knows where that server's tools come from.
#[test]
fn should_name_a_newly_added_tool_without_redrawing_its_servers_line() {
    let before = mcp_names("jira", 2);
    let mut after = before.clone();
    after.push("mcp__jira__tool_999".into());
    let injector = ToolsDiffInjector::new(
        before.clone(),
        vec![("jira".into(), before)],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    memory.append_system_reminder(first);

    let injector = tools_diff(after.clone(), vec![("jira".into(), after)], true);
    let text = injector.inject(&memory).expect("the new tool is news");

    assert!(text.contains("<tools_added>"), "added block: {text}");
    assert!(text.contains("mcp__jira__tool_999"));
    assert!(
        !text.contains("<tools_catalog>"),
        "the server's line already exists: {text}"
    );
}

/// Given a server the first turn published,
/// When one of its deferred tools disappears,
/// Then it is named in `<tools_removed>`.
#[test]
fn should_name_a_withdrawn_tool_when_it_leaves_the_available_set() {
    let before = mcp_names("jira", 3);
    let after = mcp_names("jira", 2);
    let injector = ToolsDiffInjector::new(
        before.clone(),
        vec![("jira".into(), before)],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    memory.append_system_reminder(first);

    let injector = tools_diff(after.clone(), vec![("jira".into(), after)], true);
    let text = injector.inject(&memory).expect("the withdrawal is news");

    assert!(text.contains("<tools_removed>"), "removed block: {text}");
    assert!(text.contains("mcp__jira__tool_002"));
}

/// Given the first turn published one server and a second server connects
/// afterwards,
/// When the next announcement is injected,
/// Then the late server gets its own catalog line rather than a name list —
/// MCP connects settle in the background, so a cold start routinely publishes
/// its first server while the rest are still coming up.
#[test]
fn should_announce_a_late_connecting_server_as_its_own_catalog_line() {
    let slack = mcp_names("slack", 2);
    let injector = tools_diff(slack.clone(), vec![("slack".into(), slack)], true);
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    memory.append_system_reminder(first);

    let jira = mcp_names("jira", 30);
    let mut snapshot = mcp_names("slack", 2);
    snapshot.extend(jira.iter().cloned());
    let injector = ToolsDiffInjector::new(
        snapshot,
        vec![
            ("slack".into(), mcp_names("slack", 2)),
            ("jira".into(), jira),
        ],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let text = injector.inject(&memory).expect("the late server is news");

    let lines = catalog_lines(&text);
    assert_eq!(lines.len(), 1, "only the new server is drawn: {text}");
    assert!(
        lines[0].starts_with("jira: ") && lines[0].ends_with("… (30 tools)"),
        "the late server arrives as one truncated line: {}",
        lines[0]
    );
    assert!(
        !text.contains("<tools_added>"),
        "its tools are covered by its line, not named: {text}"
    );
}

/// Given a 100-tool server whose line truncated,
/// When the server gains one more tool,
/// Then the catalog reports the new count on its one line and names nothing —
/// the model cannot tell an arriving tool from one the line withheld, so the
/// count is the honest signal.
#[test]
fn should_report_growth_of_a_truncated_bucket_as_a_count_change() {
    let before = mcp_names("jira", 100);
    let mut after = before.clone();
    after.push("mcp__jira__tool_999".into());
    let injector = ToolsDiffInjector::new(
        before.clone(),
        vec![("jira".into(), before)],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    memory.append_system_reminder(first);

    let injector = tools_diff(after.clone(), vec![("jira".into(), after.clone())], true);
    let text = injector.inject(&memory).expect("the growth is news");

    let lines = catalog_lines(&text);
    assert_eq!(lines.len(), 1, "still one line: {text}");
    assert!(
        lines[0].ends_with("… (101 tools)"),
        "the count carries the growth: {}",
        lines[0]
    );
    assert!(
        !text.contains("<tools_added>"),
        "no name list for a bucket the line truncated: {text}"
    );
}

/// Given a truncated bucket whose line was published,
/// When the bucket shrinks,
/// Then the line is redrawn with the new count — the catalog is the model's
/// one durable statement about that server, so it must not keep claiming a
/// size the server no longer has.
#[test]
fn should_redraw_a_truncated_bucket_when_it_shrinks() {
    let before = mcp_names("jira", 100);
    let after = mcp_names("jira", 99);
    let injector = ToolsDiffInjector::new(
        before.clone(),
        vec![("jira".into(), before)],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    memory.append_system_reminder(first);

    let injector = tools_diff(after.clone(), vec![("jira".into(), after)], true);
    let text = injector.inject(&memory).expect("the shrink is news");

    let lines = catalog_lines(&text);
    assert_eq!(lines.len(), 1, "still one line: {text}");
    assert!(
        lines[0].ends_with("… (99 tools)"),
        "the line restates the current size: {}",
        lines[0]
    );
    assert!(
        !text.contains("<tools_added>") && !text.contains("<tools_removed>"),
        "the count carries it, without turning into a name list: {text}"
    );
}

/// Given a truncated bucket whose line was published,
/// When the bucket is unchanged,
/// Then nothing is announced — a count that did not move is not news.
#[test]
fn should_stay_silent_when_a_truncated_bucket_is_unchanged() {
    let jira = mcp_names("jira", 100);
    let injector = tools_diff(jira.clone(), vec![("jira".into(), jira)], true);
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    memory.append_system_reminder(first);

    assert!(injector.inject(&memory).is_none());
}

/// Given a bucket that grew past one line between turns,
/// When the next announcement is injected,
/// Then its line is redrawn truncated — the catalog never spends more than a
/// line on one server, however many tools it gained.
#[test]
fn should_switch_a_bucket_to_a_truncated_line_when_it_outgrows_the_cap() {
    let before = mcp_names("jira", 2);
    let after = mcp_names("jira", 25);
    let injector = ToolsDiffInjector::new(
        before.clone(),
        vec![("jira".into(), before)],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    memory.append_system_reminder(first);

    let injector = tools_diff(after.clone(), vec![("jira".into(), after)], true);
    let text = injector.inject(&memory).expect("the growth is news");

    let lines = catalog_lines(&text);
    assert_eq!(lines.len(), 1, "still one line: {text}");
    assert!(
        lines[0].ends_with("… (25 tools)"),
        "the line switches to the truncated form: {}",
        lines[0]
    );
}

/// Given disclosure is off,
/// When a catalog is injected,
/// Then the buckets still announce and the select_tools guidance does not —
/// the assembly point gates the injector on disclosure, but the injector's own
/// switch must stay honest for callers that pass it.
#[test]
fn should_keep_the_bucketed_catalog_and_drop_the_guidance_when_disclosure_is_off() {
    let jira = mcp_names("jira", 2);
    let injector = tools_diff(jira.clone(), vec![("jira".into(), jira)], false);

    let text = injector.inject(&ContextMemory::new()).expect("catalog");

    assert_eq!(catalog_lines(&text).len(), 1);
    assert!(!text.contains("Use the select_tools tool"));
}

/// Given a bucket that fits the cap exactly,
/// When the first announcement is injected,
/// Then the line lists every name with no truncation note — the note signals
/// truncation, it is not per-server decoration.
#[test]
fn should_not_add_a_truncation_note_when_a_bucket_fits_the_cap_exactly() {
    let jira = mcp_names("jira", CATALOG_NAMES_PER_LINE);
    let injector = ToolsDiffInjector::new(
        jira.clone(),
        vec![("jira".into(), jira.clone())],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );

    let text = injector.inject(&ContextMemory::new()).expect("catalog");

    assert_eq!(
        catalog_lines(&text),
        vec![format!("jira: {}", jira.join(", "))],
        "a bucket at the cap is listed in full: {text}"
    );
}

/// Given a server whose name itself contains the catalog line's
/// `label: names` separator (a real possibility — server names come from the
/// user's `mcp.json` and are not sanitized; only the tool names are),
/// When a turn publishes its line and a second turn reports nothing new,
/// Then the line folds back into the same bucket it came from: the server is
/// recognised, so the catalog is not redrawn, and no name is invented from
/// the label's tail — the announcement is a fixed point over its own bytes.
#[test]
fn should_fold_a_catalog_line_back_into_its_bucket_when_the_server_name_contains_the_separator() {
    let server = "db: primary";
    let tools = mcp_names("db", 2);
    let injector = ToolsDiffInjector::new(
        tools.clone(),
        vec![(server.to_string(), tools.clone())],
        Vec::new(),
        std::collections::HashSet::new(),
        true,
        false,
    );
    let mut memory = ContextMemory::new();
    let first = injector.inject(&memory).expect("first announcement");
    assert_eq!(
        catalog_lines(&first),
        vec![format!("{server}: {}", tools.join(", "))],
        "the label keeps the server name verbatim: {first}"
    );
    memory.append_system_reminder(first);

    let second = injector.inject(&memory);

    assert!(
        second.is_none(),
        "an unchanged catalog must not be redrawn, and no phantom tool may \
         surface from a misparsed label: {second:?}"
    );
}

// -----------------------------------------------------------------------
// ToolsDiffInjector — the resident tier already visible from the start
// -----------------------------------------------------------------------

/// A registry with a resident server (`jira`, a table member from
/// registration) and a deferred one (`slack`). The resident tool is in
/// neither the loadable snapshot nor the catalog — the shape that used to
/// read as a first-turn arrival.
fn resident_bound_manager() -> crate::tool_registry::ToolManager {
    struct NamedMcpTool(&'static str);

    impl crate::tool::Tool for NamedMcpTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "a fixture MCP tool"
        }
        fn parameters(&self) -> &serde_json::Value {
            static SCHEMA: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
            SCHEMA.get_or_init(|| serde_json::json!({ "type": "object", "properties": {} }))
        }
        fn resolve_execution(
            &self,
            _input: serde_json::Value,
        ) -> crate::error::EngineResult<crate::tool::ToolExecution> {
            Ok(crate::tool::ToolExecution::Error(
                crate::tool::ToolErrorResult {
                    message: "fixture tools never execute".to_string(),
                },
            ))
        }
    }

    let mut manager = crate::tool_registry::ToolManager::new();
    manager.set_disclosure(true);
    manager.set_resident_servers(vec!["jira".to_string()]);
    manager.register_mcp_tool(
        "jira".to_string(),
        std::sync::Arc::new(NamedMcpTool("mcp__jira__create")),
    );
    manager.register_mcp_tool(
        "slack".to_string(),
        std::sync::Arc::new(NamedMcpTool("mcp__slack__post")),
    );
    manager
}

/// Assemble one turn's injector exactly the way `TurnFlow` does: the
/// registry's three views plus the tier the model was last told about.
fn injector_for(
    manager: &crate::tool_registry::ToolManager,
    seen: &ResidentTierMemory,
) -> ToolsDiffInjector {
    ToolsDiffInjector::new(
        manager.loadable_dynamic_tool_names(),
        manager.deferred_catalog_by_server(),
        manager.resident_tool_names(),
        seen.announced(),
        manager.disclosure_enabled(),
        manager.mcp_unified_facade_active(),
    )
}

/// Given a registry with a resident server and a deferred one,
/// When the resident tier the assembler hands over is read,
/// Then it names the resident server's tools and nothing else.
#[test]
fn should_list_only_resident_tool_names_when_a_deferred_server_is_also_registered() {
    let manager = resident_bound_manager();

    assert_eq!(
        manager.resident_tool_names(),
        vec!["mcp__jira__create".to_string()],
        "only the resident server's tools are visible from the start"
    );
}

/// Given that same registry,
/// When the first turn's injector is assembled the way the turn-flow does it,
/// Then the resident server is not drawn as a catalog line and its tools are
/// not named as added — while the deferred server's line still publishes.
#[test]
fn should_publish_only_the_deferred_catalog_when_the_registry_has_a_resident_server() {
    let manager = resident_bound_manager();
    let seen = ResidentTierMemory::new();

    let text = injector_for(&manager, &seen)
        .inject(&ContextMemory::new())
        .expect("catalog");

    assert_eq!(
        catalog_lines(&text),
        vec!["slack: mcp__slack__post".to_string()],
        "only the deferred server is published: {text}"
    );
    assert!(
        !text.contains("<tools_added>") && !text.contains("mcp__jira__create"),
        "the resident tool is already visible: {text}"
    );
}

/// Given the production two-turn path: turn 1 with the resident server up
/// (nothing announced), then the server removed,
/// When turn 2's injector is assembled,
/// Then `<tools_removed>` names the resident tool — the model was told it
/// holds that tool, so its disappearance is named rather than silent.
#[test]
fn should_name_a_withdrawn_resident_tool_when_its_server_is_removed_between_turns() {
    let mut manager = resident_bound_manager();
    let seen = ResidentTierMemory::new();

    // Turn 1: the resident tool is a table member, so it is never named.
    let first = injector_for(&manager, &seen).inject(&ContextMemory::new());
    assert!(
        !first
            .as_deref()
            .unwrap_or_default()
            .contains("mcp__jira__create"),
        "a resident tool is visible from the start: turn 1 must not name it: {first:?}"
    );
    // The flow records the tier the turn ran with (see `run_step_loop`).
    seen.remember(&manager.resident_tool_names());

    // Turn 2: the server disconnected, taking its tools with it.
    manager.remove_mcp_tools_by_server("jira");
    let text = injector_for(&manager, &seen)
        .inject(&ContextMemory::new())
        .expect("the withdrawal is news");

    assert!(text.contains("<tools_removed>"), "removed block: {text}");
    assert!(
        text.contains("mcp__jira__create"),
        "the tool the model holds as visible must be named when it goes: {text}"
    );
}

/// Given a remembered resident tier that is still up,
/// When a later turn injects,
/// Then that tier is not named — remembering it must not turn it into news.
#[test]
fn should_announce_nothing_when_the_remembered_resident_tier_is_unchanged() {
    let manager = resident_bound_manager();
    let seen = ResidentTierMemory::new();
    seen.remember(&manager.resident_tool_names());

    let text = injector_for(&manager, &seen).inject(&ContextMemory::new());
    assert!(
        !text
            .as_deref()
            .unwrap_or_default()
            .contains("mcp__jira__create"),
        "a remembered resident that is still present is not news: {text:?}"
    );
}

/// Given a deferred (non-resident) server alongside a resident one,
/// When the first turn's announcement is injected,
/// Then only the deferred server's catalog line is drawn — residency seeds the
/// announced set without masking the deferred directory.
#[test]
fn should_draw_only_the_deferred_catalog_when_a_resident_tier_is_also_present() {
    let resident = mcp_names("jira", 2);
    let deferred = mcp_names("slack", 2);

    let injector = ToolsDiffInjector::new(
        [resident.clone(), deferred.clone()].concat(),
        vec![("slack".to_string(), deferred.clone())],
        resident,
        std::collections::HashSet::new(),
        true,
        false,
    );
    let text = injector.inject(&ContextMemory::new()).expect("catalog");

    assert_eq!(
        catalog_lines(&text),
        vec![format!("slack: {}", deferred.join(", "))],
        "only the deferred server is published: {text}"
    );
    assert!(
        !text.contains("<tools_added>") && !text.contains("mcp__jira__tool_000"),
        "the resident tool is already visible: {text}"
    );
}
