---
"@mirri-ai/release": minor
---

Replay vendor thinking credentials across turns: Anthropic thinking signatures and redacted blocks, OpenAI Responses encrypted reasoning content, Gemini thought signatures (sent with the replayed function call), and Kimi preserved thinking are now stored with the session history and sent back verbatim on later requests, so multi-turn and tool-loop reasoning continuity works the way each provider requires. Credentials never appear in the UI or in exports, and are dropped quietly when the session switches to a different model, so a credential can never cause a request to fail. Also fixes thinking text being lost when a provider stream ended abruptly without its terminal event.
