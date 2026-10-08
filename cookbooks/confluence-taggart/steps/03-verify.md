---
id: verify
name: Search the store for the function
needs: [seed]
agentless: true
check:
  run: node cookbooks/confluence-taggart/confluence.js verify
---

(ignored — this step is agentless)
