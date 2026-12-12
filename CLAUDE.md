# Disk Sweeper AI — notes for AI agents (Claude Code etc.)

Disk Sweeper AI (`disk-sweeper-ai.exe`) finds what fills drive C: on Windows 11 and cleans it up in stages.
People use the GUI. Agents use the command line below. It runs the
same engine as the GUI (scan, rules, reference list, the user's past decisions, cached AI
verdicts), so it gives the same verdicts.

The README (Korean) is for people. This file is for agents.

## The rule

1. Run `scan --json`. Show the user the items: size, verdict, reason, and the path.
2. The user picks. Delete **only the ids the user chose**, in this conversation, after
   seeing the list. Never pick ids yourself, never "delete everything recommended", and
   never reuse a choice from an earlier conversation.
3. Run `delete --ids <the chosen ids> --dry-run` first and show the result. Then run it
   without `--dry-run`.
4. Report the result per id, including `skipped` files and `disk_before`/`disk_after`.

The CLI only moves items to the **Recycle Bin**. Permanent deletion, emptying the Recycle
Bin, `C:\Windows` cleanup and the DISM/powercfg buttons are **GUI-only**. Do not try to work
around that, and do not delete any of these paths with other tools (`rm`, `Remove-Item`, …).

## Never allowed

- Deleting anything the user did not choose by id in this conversation.
- Deleting with other tools instead of this CLI, or deleting the paths it refuses.
- Touching: `C:\Windows`, `Program Files`, `Program Files (x86)`, `System Volume Information`,
  pagefile/hiberfil/swapfile, `$Recycle.Bin` internals, any user's Documents, Pictures,
  Desktop, Videos, Music, OneDrive, `C:\disk-sweeper`, `C:\marmot`, `C:\lantern-festival`,
  `.ssh`/`.aws`/`.gnupg` and other secret folders, browser profiles, cookies, passwords,
  history. The engine never offers these, and refuses them again before deleting.
- Registry cleaning. API keys.
- Editing `data\reference.json`, `data\excluded.json`, `cache\ai-cache.json` or
  `cache\cli-last-scan.json` by hand.

## Running it

The exe is a Windows GUI program. Shells wait for it and print its output only when
its output is captured:

- Git Bash / Claude Code's Bash tool: run it normally.
- PowerShell: pipe it, e.g. `& .\disk-sweeper-ai.exe scan --json | Out-String`, then read
  `$LASTEXITCODE`.
- cmd.exe does not wait for GUI programs: use PowerShell or Bash instead.

A scan takes about 10–20 s (walk mode). It is faster when run as administrator (MFT).
Output language follows `--lang ko|en` (default `en`). Reasons, titles and categories are
translated. `id`, `kind`, `verdict` and the other codes never are.

## Commands

```
disk-sweeper-ai scan [--json] [--stage 0|1|2|3|info] [--walk] [--lang ko|en]
disk-sweeper-ai delete --ids a,b,... [--dry-run] [--walk] [--lang ko|en]
disk-sweeper-ai exclude --ids a,b,...      # "don't show again" (same list as the GUI)
disk-sweeper-ai exclude --list
disk-sweeper-ai exclude --remove a,b,...   # show them again (id or path)
```

- `scan` without `--json` prints a short text list with ids.
- `delete` scans again first, so ids must come from a recent `scan`. An id that no longer
  matches anything is refused (`unknown_id`).
- `scan` remembers what it printed (`cache\cli-last-scan.json`, 24 hours). `delete` refuses an
  id that no recent scan showed (`not_scanned`), or whose folders changed or whose size grew by
  more than 10% (and 1 MB) since then (`changed`). Then run `scan` again and show the user the
  new list; never retry with other ids.
- A delete that succeeds is remembered like in the GUI: that path is recommended next time.

### Exit codes

| code | meaning |
|---|---|
| 0 | done (for `delete`: every id recycled, or dry-run OK) |
| 1 | usage error (unknown command or option, missing `--ids`). Nothing was done |
| 2 | at least one id was refused or unknown (the rest were done) |
| 3 | at least one item failed or was only partly moved (locked files, access denied) |

### `scan --json`

```jsonc
{
  "schema": 1,
  "lang": "en",
  "admin": false,
  "scan_mode": "walk",            // or "mft"
  "scan_note": "…",               // why MFT was not used, or null
  "disk": { "drive": "C:", "total_bytes": 0, "free_bytes": 0, "used_bytes": 0, "used_pct": 90.8 },
  "recommended_bytes": 0,         // sum of the stages below. Recommended = verdict delete decided by
                                  // user, rule or rule+ai; rule_unconfirmed is never recommended
  "stages": [ { "stage": 0, "title": "…", "items": 10, "listed_bytes": 0,
                "recommended_bytes": 0, "needs_admin_bytes": 0 } ],
  "items": [ {
    "id": "636bdb548601",         // 12 hex chars, the same for the same path on every run
    "stage": 3,                   // 0 basic cleanup, 1 AppData, 2 profile tool folders, 3 build outputs
    "kind": "build_output",       // cache | browser_cache | build_output | app_leftover | toolchain
                                  // | temp | logs | recycle_bin | windows | big_file
    "title": "…", "category": "…", "owner": "…",
    "path": "C:\\Tools\\x\\target",
    "targets": [ { "path": "…", "contents_only": false, "filter": "" } ],
    "size_bytes": 0, "files": 0, "modified": "2026-12-12",
    "verdict": "delete",          // delete | hold | keep
    "reason": "…",                // one plain sentence
    "decided_by": "rule",         // user | rule | rule+ai | rule_unconfirmed
    "rule_verdict": "delete", "ai_verdict": null,
    "needs_admin": false,
    "delete_mode": "permanent",   // what the GUI does: permanent | recycle | empty_recycle_bin
    "cli_deletable": true,        // false: delete --ids refuses it (see cli_refusal)
    "cli_refusal": null           // windows_tier | permanent_only | needs_admin | info_only
  } ],
  "info": [ { "id": "…", "kind": "big_file", "category": "…", "path": "…", "size_bytes": 0,
              "modified": "…", "verdict": "info", "reason": "…",
              "cli_deletable": false, "cli_refusal": "info_only" } ],
  "windows_official_tools_only": { "windows_old_bytes": 0, "windows_bt_bytes": 0, "hiberfil_bytes": 0 },
  "hidden_by_exclude": 0
}
```

`verdict` is the final verdict: the user's own past decision first, then sure rules, then
rules plus AI. When rules and AI disagree it is `hold`, and `reason` says so. `hold` and
`keep` items can still be deleted if the user picks them. Say the verdict when you show them.
`delete_mode: permanent` items (stage 0 caches, stage 3 build outputs) still go to the
Recycle Bin from the CLI.

### `delete --ids` result

```jsonc
{
  "dry_run": false,
  "disk_before": { … }, "disk_after": { … },
  "log": "C:\\disk-sweeper\\logs\\delete-20261212-145337.log",
  "results": [ {
    "id": "636bdb548601",
    "status": "recycled",         // recycled | partial | failed | refused | dry_run
    "path": "…", "title": "…", "size_bytes": 0,
    "moved_to_recycle_bin_bytes": 0, "files": 0,
    "reason": null,               // why refused / dry run
    "skipped": [ { "path": "…", "error": "…" } ],   // first 20 files left in place
    "skipped_total": 0
  } ]
}
```

Refusal reasons: `unknown_id`, `not_scanned`, `changed` (both with a `detail` text), `info_only`
(view-only big files), `excluded` (hidden with "don't show again"), `windows_tier` (C:\Windows
items: GUI as administrator only), `permanent_only` (emptying the Recycle Bin), `needs_admin`.
A path that fails the safety check is refused with the check's message. Right before deleting,
the engine checks each target on disk too: a junction or symbolic link anywhere in the path
(including the target itself), a real (final) path that fails the rules, or a browser profile
inside the folder refuses the item. If the delete log cannot be written, every item is refused.

Items too large for the Recycle Bin make Windows ask before deleting them permanently.
Let the user answer that dialog. Do not answer it yourself.

### `exclude`

`exclude --ids` / `--remove` print `{"results":[{"id","status","path"}]}`. Statuses:
`excluded`, `already_excluded`, `restored`, `refused`. `exclude --list` prints
`{"excluded":[{"id","path","title","at"}]}`.

## Developing

- `cargo build --release`. The exe icon needs `windres` (gnu) or `rc.exe` (msvc).
- `cargo test --release`. Every UI string must be in `locales/app.yml` in both `en` and
  `ko` (a test checks this).
- While testing, never delete real files. Use `--dry-run`, or throwaway folders you made.
- The GUI refuses unknown options and bad values (a message box, no window, exit code 1), so a
  `--dry-run` typo never opens a real window. Do not launch the GUI with a guessed option.
  `DISK_SWEEPER_LOG_DIR` redirects logs. `DISK_SWEEPER_INSTANCE=<tag>` gives a test window its own
  single-instance lock, so it can run beside the user's open window. GUI flags for screenshots:
  `--dry-run --no-admin-prompt --lang ko|en --theme dark|light`.
- Commit locally. Push only when the user asks.
