# Security policy

## Reporting a vulnerability

Please report security issues privately through GitHub's
[private vulnerability reporting](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-writing-information-about-vulnerabilities/privately-reporting-a-security-vulnerability)
for this repository ("Report a vulnerability" under the Security tab). Do
not open a public issue for a vulnerability.

Include what you found, how to reproduce it, and the impact you expect. We
will acknowledge the report, keep you informed while we fix it, and credit
you in the advisory unless you prefer otherwise.

## Scope

River Pilot runs shell commands and edits files for its agents on the machines it
is installed on. Reports about escaping the approval policy, reaching a
user's threads through the phone listener or a linked host without being
paired or linked, leaking secrets into telemetry, or running code through a
crafted transcript or repository are all in scope. `apps/ios/SECURITY.md`
and `apps/android/SECURITY.md` are the threat models of the phone apps and
their direct connection to the daemon.
