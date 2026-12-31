# Reading these docs with a coding agent

The documentation at `docs.quantforge.rs` is there for tools as well as for
people. A coding agent can search it and read it as Markdown, in the version you
use, instead of going by what it remembers.

An agent gets the latest release, unless it asks for another version. `next` is
what is on `main` and unreleased: a command or a flag that only `next` has is
refused by the `quantforge` that `cargo install` gives.

## The MCP server

`https://docs.quantforge.rs/api/mcp` is an MCP server over streamable HTTP. It
needs no key, and its tools only read.

For Claude Code:

```bash
claude mcp add --transport http quantforge-docs https://docs.quantforge.rs/api/mcp
```

For Codex:

```bash
codex mcp add quantforge-docs --url https://docs.quantforge.rs/api/mcp
```

For everyone who works on a project, commit a `.mcp.json` in its root. Claude
Code and GitHub Copilot read it:

```json
{
  "mcpServers": {
    "quantforge-docs": {
      "type": "http",
      "url": "https://docs.quantforge.rs/api/mcp"
    }
  }
}
```

Any other agent that takes an MCP server over streamable HTTP needs the address
alone.

| Tool | Gives |
| --- | --- |
| `search` | the pages that have every word of a query, and the parts that match |
| `get_page` | a page as Markdown, or the part of it under one heading |
| `list_pages` | the pages of a version, in their sections |

Each takes a `version`, such as `v0.2`, or `next`. Of a page too long for one
answer, `get_page` gives the start and a list of the parts.

One IP address can send at least 120 messages a minute. Beyond that the server may
answer with the status 429, and `Retry-After` says how many seconds to wait.

## Without MCP

The same text has addresses of its own, for an agent that only fetches pages:

| Address | Has |
| --- | --- |
| `/llms.txt` | the pages of the latest release, each with a line of what it is about |
| `/llms-full.txt` | all of them in one file |
| `/v0.2/llms.txt`, `/v0.2/llms-full.txt` | the same for one version; `next` has them too |
| `/v0.2/changelog.md` | one page as Markdown: its address with `.md` |

A page's address without `.md` gives the Markdown as well, to a request that
prefers it to HTML:

```bash
curl -H 'Accept: text/markdown' https://docs.quantforge.rs/v0.2/changelog
```

Each page begins with its address, its version, its source at a commit and the
date of its last change, so an answer can say what it was taken from.
