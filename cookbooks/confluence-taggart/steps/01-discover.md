---
id: discover
name: Find the pages about the function
check:
  run: node cookbooks/confluence-taggart/confluence.js check "$COOKBOOK_OUTPUT"
revise:
  max-attempts: 2
---

Find the pages in the `${{ inputs.space || 'NetSuite' }}` Confluence space that
document **${{ inputs.function || 'Pick Order' }}**: what it is, how it is
configured, how it behaves, and its known issues and release notes. Use `cloudId`
`a463d72a-0f2a-40c5-bfc0-7b70b5cd6abf` on every call.

Use only the `2751722c_` tools, never `web_fetch`: Atlassian's REST API answers
an unauthenticated request with only the public spaces, which is not this one.
If you have no `2751722c_` tools, the connection was not attached to this
session. Then call `output` at once with an empty `pages` and a `why` that says
so, and stop.

1. Search with `2751722c_searchConfluenceUsingCql`, starting from
   `space = "${{ inputs.space || 'NetSuite' }}" AND type = page AND title ~ "${{ inputs.function || 'Pick Order' }}"`,
   then widen to `text ~` the same phrase. Try the obvious variants of the name
   too (for "Pick Order": "Pick Orders", "Order Picking").
2. When a page is clearly about the function, list its children with
   `2751722c_getConfluencePageDescendants`; sections are often split across them.
3. If a title or excerpt leaves you unsure, read the page with
   `2751722c_getConfluencePage` (`contentFormat: markdown`) before deciding.

Keep a page when it is substantially about the function. Leave out pages that
only mention it in passing, index or table-of-contents pages with no prose of
their own, and archived or personal pages. Order the pages most relevant first,
and keep at most ${{ inputs.max-pages || '25' }}.

When you are done, call the `output` tool once with:

- `pages`: one line per page, `<page id> <title>`, where the id is the numeric
  Confluence page id. Nothing else on the lines.
- `why`: a short note on how you searched and what you left out.
 