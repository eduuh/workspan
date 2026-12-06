---
name: coding-principles
description: "Language-agnostic coding principles: maintainability, readability, small functions, error handling. Use when writing or refactoring code, or judging code quality in a review."
when: Implementing features, refactoring code, or reviewing code quality.
keywords: [coding-principles, coding, principles, language-agnostic, maintainability, readability, quality, implementing, features, refactoring, code, reviewing]
---
1. Read the applicable repository instructions and nearby conventions.
2. Load `workspan skills render coding-principles-reference` and apply its standards within the
   requested scope. It is the full reference, not another workflow.
3. Prefer the simplest maintainable change. Preserve existing behavior, handle errors
   explicitly, and avoid unrelated cleanup or speculative abstractions. Let the code explain
   itself: no separate docs files, and comments only for a non-obvious "why".
4. Verify with the repository's relevant checks before reporting completion.
