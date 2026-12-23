# Security policy

Pronto holds people's tasks, notes and calendars, and many instances run on
the open internet. Security reports are welcome and taken seriously.

## Reporting a vulnerability

**Please don't open a public issue for a security problem.** Report it
privately through GitHub instead:
[Report a vulnerability](https://github.com/johnchque/pronto-server/security/advisories/new)
(the repository's *Security* tab → *Report a vulnerability*).

Useful things to include:

- what an attacker can do (read someone else's data, log in as them, crash
  the server, …) and what they need first (an account, a shared space,
  nothing);
- the steps or requests to reproduce it, and the version or commit;
- anything about your setup that matters (behind a proxy, `PRONTO_SIGNUP`,
  managed database).

## What to expect

Pronto is maintained by one person in their spare time, so these are
targets, not promises:

- an answer that the report arrived within **7 days**;
- an assessment (confirmed or not, and how serious) within **14 days**;
- for confirmed issues, a fix and a release as soon as practical, then a
  published advisory crediting you (unless you'd rather not be named).

Please give the fix time to land before you talk about the issue publicly;
we'll agree on a date together.

## Supported versions

Pronto is early (0.x). Only the latest release and `main` get security
fixes; upgrading is the fix for older versions (see
[docs/DEPLOY.md](docs/DEPLOY.md#upgrading)).

## In scope

The server in this repository: its API, authentication and sessions,
access between users and shared spaces, sync, import/export, and the Docker
image and compose files. The example page in `examples/showcase` is a demo,
but reports about it are welcome too.

Out of scope: problems that need control of the server or its database
already, weaknesses in a deployment that ignores
[docs/DEPLOY.md](docs/DEPLOY.md) (for example serving plain HTTP on a public
address), and denial of service by sheer traffic volume. Issues in
dependencies are best reported upstream; tell us too if Pronto is affected.

## Running it safely

[docs/DEPLOY.md](docs/DEPLOY.md) covers HTTPS, backups and encryption at
rest. In short: put HTTPS in front of the server, keep `PRONTO_SIGNUP=closed`
unless you mean to let anyone sign up, use a strong database password, and
upgrade when a release fixes a security issue.
