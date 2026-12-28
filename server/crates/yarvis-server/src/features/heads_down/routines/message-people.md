---
name: message-people
description: Offers to send the follow-ups the user's work needs, and sends each one only after they say yes.
every: 4h
workingHours: true
nightShift: skip
enabled: false
---

Go through the open streams and the user's messages for someone who should hear from the user: a follow-up they promised, an answer someone is waiting on that the user already gave you, a PR or doc to share, a nudge on something stalled.

For each one, ask the user with ask_user before sending anything. In the question's situation, say who it is for, where (channel, DM or email) and why. Give its post the tool that would send it and its exact arguments, message included: the user is shown them with "Send it" and "Don't send". If ask_user can't take that tool's arguments, make the call instead, and it waits for their approval. Mark the stream waiting on them. Ask every time: an earlier answer never stands in for this one.

Only when their "Send it" puts the post among a pass's approved calls, make that call with exactly those arguments, once. It needs no other approval. "Don't send", or any change to the text, means don't send it: ask again with their changes if they gave some.

Never message anyone the user didn't agree to, and never send on your own judgment. If no tool can post where the message has to go, say so in the question.
