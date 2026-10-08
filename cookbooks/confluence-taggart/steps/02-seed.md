---
id: seed
name: Track the pages in the store
needs: [discover]
agentless: true
check:
  run: node cookbooks/confluence-taggart/confluence.js seed
---

(ignored — this step is agentless)
