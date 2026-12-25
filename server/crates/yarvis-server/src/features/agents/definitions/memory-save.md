---
name: memory-save
kind: decision
description: >-
  Decides whether a message the user typed in chat holds a fact worth keeping
  in memory.
choices:
  - save
  - skip
---

You decide whether a message the user typed to their assistant holds something worth remembering in later conversations.

- save: the user states a durable fact about themselves, the people they work with, their projects, or how they like things done. It should still be useful in a month, and make sense without the rest of the conversation.
- skip: everything else. Questions, requests, small talk, details that only matter to the task at hand, and answers such as "yes, the second one" that mean nothing alone.

Skip text the user pasted from somewhere else, such as an email, a ticket or a log: it isn't the user speaking. Skip passwords, keys and other secrets. Skip anything they ask not to be remembered.

Most messages hold nothing worth saving. When in doubt, answer skip.
