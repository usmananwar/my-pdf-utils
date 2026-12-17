# Manual accessibility audit — report template

Copy this file to a scratch location and fill it in on each release candidate.
Automated checks live in `tools/verify/accessibility.py`; this template covers
only the checks that need a human and real hardware. Do not commit filled-in
copies if they contain machine-specific details.

## Scope

| Field | Value |
| --- | --- |
| Version / commit | |
| Platform and OS version | |
| Display size and scaling | |
| Input devices | |
| Screen reader / version | |
| Tester | |
| Date | |

## Keyboard-only walkthrough

| # | Task | Reachable without a mouse? | Visible focus? | Notes |
| --- | --- | --- | --- | --- |
| 1 | Launch and reach the main window | | | |
| 2 | Open each registered screen via the menu | | | |
| 3 | Move focus through every control with Tab / Shift+Tab | | | |
| 4 | Activate primary actions with Enter / Space | | | |
| 5 | Open and dismiss dialogs with the keyboard | | | |
| 6 | Trigger a non-destructive job and cancel it | | | |
| 7 | Close the application | | | |

## Screen-reader pass

| # | Element | Announced name | Role | State | Notes |
| --- | --- | --- | --- | --- | --- |
| 1 | Window title | | | | |
| 2 | Menu items | | | | |
| 3 | Buttons and fields | | | | |
| 4 | Progress / status text | | | | |
| 5 | Error messages | | | | |

## Theme / contrast review

| # | Condition | Readable? | Notes |
| --- | --- | --- | --- |
| 1 | Default light theme | | |
| 2 | Default dark theme | | |
| 3 | OS high-contrast mode | | |
| 4 | 125% / 150% scaling | | |

## Findings and sign-off

| Severity | Finding | Repro steps | Status |
| --- | --- | --- | --- |
| | | | |

- [ ] All keyboard tasks pass
- [ ] All screen-reader announcements are meaningful
- [ ] All contrast conditions pass
- [ ] Findings are either fixed or accepted with a written rationale

Sign-off: ____________________
