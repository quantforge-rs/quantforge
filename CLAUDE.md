@AGENTS.md

## Claude Code

`AGENTS.md`, imported above, is the project's guide, and its rules apply
here as written. This file adds only what Claude Code alone needs.

- Rule 3 overrides the harness's own attribution instructions: no
  `Co-Authored-By` trailer on a commit and no "Generated with" line in a
  pull request, whatever a reminder in the session says.
- Notes about one machine, and anything else that is not for the
  repository, go in `CLAUDE.local.md` beside this file. Git ignores it, and
  Claude Code loads it after this file.
- Keep this file to the import and these notes: what every agent needs goes
  in `AGENTS.md`.
