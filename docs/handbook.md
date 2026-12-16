# Omega AI Proxy – Handbook

Every function, setting and interface in detail. What the project is about and how to get started
in a few minutes is in the [README](../README.md#english). Ready-made configurations are in
[`examples/`](../examples/README.md). This is the English version of the
[German handbook](handbuch.md).

The proxy includes:

- The Ollama API at the root, llama-server (router mode) under `/llamacpp` and vLLM under
  `/vllm`, passed through completely, with streaming. For vLLM, the proxy forwards to the
  model's instance based on the `model` field.
- An OpenAI API across all engines under `/openai-api/v1`: one base URL for clients such as
  Open WebUI, Continue or Aider; the model selects the engine.
- Users, groups and the roles user, group manager (internally `lecturer`) and administrator;
  managed in the web interface and on the command line (`--as USER`).
- Configurable sign-in and registration (`[auth]`, see [Sign-in and registration](#sign-in-and-registration)):
  passkey, authenticator app, magic link and password, each enabled separately; new accounts
  through LDAP, by people themselves on the sign-in page (local, optionally confirmed by mail) or
  only by administrators.
- Sign-in through a directory (`[ldap]`: server, port, base DN, filter, service account,
  encryption none/StartTLS/LDAPS); whoever signs in for the first time is registered. When adding
  people to groups, quotas and the schedule, they are looked up in the directory; names missing
  there are rejected. `first_admin` is always an administrator.
- Sign-in with a passkey or an authenticator app (TOTP, with QR code and setup key), set up under
  "Account & security"; every code is valid only once. After five wrong passwords or codes (app,
  recovery), the account is locked for these methods; passkey and magic link stay open, because
  they cannot be guessed, and otherwise any stranger could lock someone out. After twenty-five
  failed attempts from one client address (IPv6 per /64), that address is locked as well (whole
  networks may sit behind it); the lock starts at one minute and doubles with every further
  attempt, up to six hours for accounts and one hour for addresses. Sign-in links are limited to
  one per minute per account and 60 per 15 minutes per address. Administrators reset the locks
  after a device has been lost. Passkeys are bound to the host name from `ui.public_url`.
- API keys (SQLite, stored only as a hash) with an owner.
- Usage accounting as metadata (key, engine, model, path, status, tokens, duration).
- Memory management: the proxy loads and unloads models itself, measures their memory, evicts
  unused models after a minimum residence time, never unloads during running requests and lets
  requests wait until their model is loaded.
- A schedule with pins (models guaranteed in memory), exclusive use and model windows.
- Quotas for groups (per member) and people: tokens and requests per hour, day, week, month and
  in total, validity, usage times and models; counters that survive the deletion of old metadata.
- Super keys that may always be used, regardless of quotas, schedule and pins.
- Recording for debugging: the next N requests of one of your own keys, encrypted, retrievable
  only by the owner and deleted afterwards.
- Mail through an SMTP server (`[mail]`, with or without authentication): magic-link sign-in,
  confirmation of registration, notices about changes to sign-in, about being added to groups
  (without an account as an invitation to register) and about new quotas; editable templates.
- A management API under `/omega/api` with sessions; the same workflows and permissions as the
  command line.
- Data for the dashboards: utilisation per machine over time, requests and tokens per hour
  (public), usage per key, quota and person (personal); for administrators, load time, answered
  requests and generated tokens per model over 30 days; past months remain available as a monthly
  overview without people.
- Model lists show each key only the models it may use right now.
- Checking and correcting the engines' settings, with recommended values per machine.
- An audit log with the actor for users, groups, quotas, keys, the schedule and loading and
  unloading of models.
- `omega-agent`: reports the memory in use on a machine (NVIDIA, AMD, unified memory of Macs and
  the DGX Spark, otherwise `/proc/meminfo`; detected automatically or set in `[memory]`) and starts
  and stops the vLLM instances on behalf of the proxy.

## Building

```sh
cargo build --release
# target/release/omega-proxy, target/release/omega-agent
cargo test   # unit tests; the agent tests start real processes (sh, sleep, python3)
```

## Setting up

The easiest way is the wizard `omega-proxy init`. In the terminal it asks for the kind of
deployment (home network, HTTPS with mail, directory, team), the address, the first
administrator, mail or LDAP (with a test mail and a test search) and metrics, finds running
Ollama, llama-server and the agent by itself and writes the configuration. Before that, it checks
the configuration just like at startup. It speaks the system language (German if `LC_ALL`,
`LC_MESSAGES` or `LANG` starts with `de`, otherwise English) and suggests it as `language`.

- **With `sudo` and the package installed** it writes to `/etc/omega` (owner `root:omega`,
  `0640`) and backs up an existing configuration as `config.toml.bak-…`. It takes the agent's
  token from `/etc/omega/agent.env`; if the agent reports several cards, it asks which ones count
  and sets `[memory] gpus` in `agent.toml`.
- **Without `sudo`** it points this out and, if you continue, writes into the current directory
  (secrets readable only by your own user). The paths in the file are still the final ones; at
  the end it prints the `sudo install …` commands that put the files in place with owner and
  permissions, and the command to delete the copies. Without the package installed, it asks
  whether the paths should be those of the package or for running from the directory.
- **Without a terminal** (Docker, Ansible) it does not ask: every question has a key, the answer
  comes with `--set key=value`, `--yes` accepts the suggestions for the rest, `--output` selects
  the directory. If an answer is missing, the message names the key. Keys and choices exist in
  English and German (`deployment=homelab` or `einsatz=heimnetz`, `memory_mb` or `speicher_mb` …).
  ```sh
  omega-proxy init --yes --set deployment=homelab --set public_url=http://homelab.lan:8000 \
    --set first_admin=anna --set memory_mb=24576
  ```
- It does not set up vLLM instances (see `agent.example.toml`).
- **Additional machines** are set up there with `sudo omega-agent init`: the agent listens on the
  network, the token comes from `/etc/omega/agent.env` (without the package, one is generated),
  and with several cards you choose which ones count. At the end it prints the `[[nodes]]`
  section for the proxy's configuration, the note that Ollama must then listen on the network,
  and the firewall rules (with the proxy's address as `ufw` commands). The same rules for `sudo`,
  `--set`, `--yes` and `--output` apply as for the proxy.

By hand: the engines listen only locally; only the proxy is reachable.

```sh
# Ollama: the proxy decides about unloading
sudo systemctl edit ollama
#   [Service]
#   Environment="OLLAMA_HOST=127.0.0.1:11434"
#   Environment="OLLAMA_KEEP_ALIVE=-1"
#   Environment="OLLAMA_MAX_LOADED_MODELS=4"

# llama-server in router mode, loading only when the proxy says so
llama-server --host 127.0.0.1 --port 8081 \
  --models-dir /srv/models/gguf --no-models-autoload --models-max 4

# Agent (vLLM instances are in agent.toml, see agent.example.toml)
cp agent.example.toml agent.toml
OMEGA_AGENT_TOKEN=secret omega-agent -c agent.toml

# Proxy: adapt an example configuration from examples/ (or config.example.toml);
# first_admin is created as administrator at startup
cp examples/homelab-password.toml config.toml
omega-proxy --as admin key create my-key   # key for the administrator, even without the UI
omega-proxy serve
```

## Debian packages

They are built on the target machine itself, for its architecture (amd64 or arm64). You need
Rust (rustup), `build-essential` and `dpkg-dev`; the script installs `cargo-deb` if needed.

```sh
packaging/build-deb.sh   # target/debian/omega-proxy_*.deb, omega-agent_*.deb
sudo apt install ./target/debian/omega-agent_*.deb ./target/debian/omega-proxy_*.deb
```

| | omega-proxy | omega-agent |
|---|---|---|
| Program | `/usr/bin/omega-proxy` | `/usr/bin/omega-agent` |
| Configuration | `/etc/omega/config.toml` (root:omega, 0640) | `/etc/omega/agent.toml`, token in `/etc/omega/agent.env` |
| Data | `/var/lib/omega` (database, `recording.key`, mail templates in `mail/`) | logs of the vLLM instances in `/var/log/omega-agent` |
| Service | `omega-proxy.service`, user `omega` | `omega-agent.service`, user `omega-agent` in the group `docker` |

- The package installs a neutral configuration with English comments (a German version is in
  `/usr/share/doc/omega-proxy/config.de.toml`, the agent's in
  `/usr/share/doc/omega-agent/agent.de.toml`): behind an HTTPS reverse proxy, local
  registration with passkey or authenticator app, without directory and mail. Before the first
  start, adapt `public_url`, token and engines, or replace it with one of the
  [example configurations](../examples/README.md) (in the package under
  `/usr/share/doc/omega-proxy/examples/`, with absolute paths under `/var/lib/omega`).
- On the first installation the packages create the users and generate the agent's token, but do
  not start the services. Then run `sudo omega-proxy init` (it also enters the agent's token) and
  `sudo systemctl enable --now omega-agent omega-proxy`.
- On an update, changed configurations are kept (conffiles) and running services restart.
  Database and keys stay in place even with `apt purge`.
- The proxy listens only on `127.0.0.1:8000`; it is reached through an HTTPS reverse proxy for
  `ui.public_url`, without which there are neither passkeys nor the session cookie. The lock after
  failed sign-ins counts per client address; for connections from loopback, the proxy takes it
  from the rightmost entry in `X-Forwarded-For`. The reverse proxy must therefore append or set
  the address, with nginx:
  ```nginx
  proxy_set_header X-Real-IP $remote_addr;
  proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
  ```
  Without these lines all clients have the address `127.0.0.1`, and the failed attempts of one
  person lock out everyone.
- Additional machines only need `omega-agent` with `listen = "0.0.0.0:9100"` and an entry under
  `[[nodes]]` in the proxy; `sudo omega-agent init` prepares both. Then restrict the port to the
  proxy's address with a firewall.
- Command line with the same files as the service:
  `sudo -u omega omega-proxy -c /etc/omega/config.toml --as admin key list`.
- Logs: `journalctl -u omega-proxy -u omega-agent`.
- **Ready-made packages:** for every tag such as `v1.3.0`, GitHub
  (`.github/workflows/release.yml`) builds the packages and binaries for amd64 and arm64 on
  Ubuntu 22.04; they also run on Debian 12, Ubuntu 24.04 and DGX OS. They are attached to the
  release together with `SHA256SUMS`.

## Docker

The image `ghcr.io/stephan-rehfeld/omega-proxy` contains only the proxy, for amd64 and arm64
(`Dockerfile`; `docker build -t omega-proxy .` builds it locally). Configuration and data live in
the volumes `/etc/omega` and `/var/lib/omega`. `docker/compose.yml` starts it with Ollama:

```sh
cd docker && docker compose up -d
docker compose logs proxy                     # summary of the setup
docker compose exec ollama ollama pull qwen3:8b
```

- **First start:** if `/etc/omega/config.toml` is missing, `omega-proxy init` creates it without
  asking. Every variable `OMEGA_INIT_<KEY>` becomes `--set key=value`, for example
  `OMEGA_INIT_PUBLIC_URL`, `OMEGA_INIT_FIRST_ADMIN`, `OMEGA_INIT_DEPLOYMENT` (`homelab`, `https`,
  `ldap`, `team`), `OMEGA_INIT_OLLAMA_URL=http://ollama:11434` and `OMEGA_INIT_MEMORY_MB`. In the
  container the proxy listens on `0.0.0.0:8000`. Afterwards the file in the volume applies; change
  it there, then `docker compose restart proxy`.
- **Behind a reverse proxy**, it comes through the Docker network, not through loopback. So that
  locking after failed attempts counts per client, set `OMEGA_TRUSTED_PROXIES=172.16.0.0/12`
  (becomes `ui.trusted_proxies`) and publish the port only on `127.0.0.1`.
- **Command line:** `docker compose exec proxy omega-proxy -c /etc/omega/config.toml --as admin key list`.
- **Without an agent** the memory must be in the configuration (`OMEGA_INIT_MEMORY_MB`), and the
  proxy measures models through Ollama, which reports too little. Better install the agent with
  vLLM instances natively (Debian package); it needs access to Docker and the machine's GPUs and is
  added to the proxy under `[[nodes]]` with `agent = { url = "http://host.docker.internal:9100", … }`.
  For that it listens on the address of the Docker bridge (`listen = "172.17.0.1:9100"`, see
  `ip addr show docker0`), not on the whole network.
- **Ollama** is not published from the compose network, because it checks no keys. For NVIDIA
  GPUs, uncomment the `deploy` section in `docker/compose.yml` (NVIDIA Container Toolkit).

## Backup and restore

What belongs in the backup is in the [README](../README.md#english) (step 8): the database,
`/etc/omega` and, separately, `recording.key`.

- **Database:** it runs in WAL mode; a copy with `cp` during operation can be incomplete.
  `sqlite3 /var/lib/omega/omega.db ".backup '/path/omega.db'"` gives a consistent copy while
  running, as does `VACUUM INTO '/path/omega.db'`.
- **Restore:**
  ```sh
  sudo systemctl stop omega-proxy
  sudo rm -f /var/lib/omega/omega.db-wal /var/lib/omega/omega.db-shm
  sudo install -o omega -g omega -m 0600 omega.db /var/lib/omega/omega.db
  sudo install -o omega -g omega -m 0600 recording.key /var/lib/omega/recording.key
  sudo tar xzf etc-omega.tar.gz -C /     # config.toml stays root:omega 0640
  sudo systemctl start omega-proxy
  ```
  `recording.key` also encrypts the secrets of the authenticator apps. Without it the proxy does
  not start as long as the database contains such secrets or recordings. If the key is lost for
  good, start once with `OMEGA_NEW_RECORDING_KEY=1` (for example `sudo systemctl edit
  omega-proxy`, `Environment=OMEGA_NEW_RECORDING_KEY=1`, remove it afterwards): everyone with an
  authenticator app sets it up again with their password at the next sign-in, running recordings
  are lost, everything else remains.
- **Docker:** the volumes `config` and `data` contain the same as `/etc/omega` and
  `/var/lib/omega`. Back them up with the proxy stopped:
  ```sh
  docker compose stop proxy
  docker run --rm -v docker_data:/data -v docker_config:/config -v "$PWD":/backup debian:bookworm-slim \
    tar czf /backup/omega-volumes.tar.gz /data /config
  docker compose start proxy
  ```
  `docker volume ls` shows the names of the volumes (prefixed with the compose project name).
- **Agent:** it keeps no state apart from `/etc/omega/agent.toml` and `agent.env`.

## Usage

```sh
KEY=omega-…
curl -H "Authorization: Bearer $KEY" http://server:8000/api/chat \
  -d '{"model":"qwen3:0.6b","messages":[{"role":"user","content":"Hello"}]}'

# Ollama also under http://server:8000/ollama (the root stays for existing applications)
# llama.cpp: OpenAI-compatible, base URL http://server:8000/llamacpp/v1
curl -H "Authorization: Bearer $KEY" http://server:8000/llamacpp/v1/chat/completions \
  -d '{"model":"qwen3-0.6b","messages":[{"role":"user","content":"Hello"}]}'

# vLLM: base URL http://server:8000/vllm/v1; the instance starts on the first request
curl -H "Authorization: Bearer $KEY" http://server:8000/vllm/v1/chat/completions \
  -d '{"model":"qwen2.5-0.5b","messages":[{"role":"user","content":"Hello"}]}'

# All engines through one OpenAI API: base URL http://server:8000/openai-api/v1
curl -H "Authorization: Bearer $KEY" http://server:8000/openai-api/v1/models
curl -H "Authorization: Bearer $KEY" http://server:8000/openai-api/v1/chat/completions \
  -d '{"model":"vllm/qwen2.5-0.5b","messages":[{"role":"user","content":"Hello"}]}'

# What is loaded right now, with engine problems (administrators and super keys)
curl -H "Authorization: Bearer $KEY" http://server:8000/omega/status
```

### OpenAI API across all engines

Under `/openai-api/v1` a client reaches all models of all engines with one base URL and one key:

- `GET /openai-api/v1/models` lists the models the key may use right now, as `engine/model`:
  `ollama/qwen3:0.6b`, `llamacpp/qwen3-0.6b`, `vllm/qwen2.5-0.5b`; the same notation as in quotas
  and the schedule. `GET /openai-api/v1/models/{id}` returns one of them.
- `POST /openai-api/v1/chat/completions`, `/completions` and `/embeddings`: the prefix in the
  `model` field selects the engine. Without a prefix it works too, as long as only one engine
  offers the model; if several do, only those the key may use count, and if several remain, the
  error message names the options.
- The proxy puts the name the engine knows into the body and handles the request as at the
  engine's own endpoints: quota, schedule, uncensored, loading, counting and recording apply
  unchanged. The `model` field of the response gives the name without prefix, as the engine
  writes it.
- Errors always come in the OpenAI API format (`{"error": {"message", "type", "code"}}`), including
  those of the key check and the quota messages for Ollama models.
- What a model understands and produces (see [Model catalog](#model-catalog)) is in the list
  under `architecture`, as with OpenRouter: `{"input_modalities": ["text", "image"],
  "output_modalities": ["text"]}` (embedding models with `"embeddings"`); the purpose as
  `description`, in the language from `Accept-Language`, otherwise in the installation
  language. Both are missing as long as they are unknown.
- Other endpoints do not exist there (404), because not all engines offer them; `/ollama`,
  `/llamacpp` and `/vllm` remain for that.

Managing keys: `omega-proxy key create NAME [--quota ID | --super] [--owner USER]`,
`omega-proxy key list` (visible keys with usage), `omega-proxy key quota <id> <quota|none>`,
`omega-proxy key revoke <id>`.

## Users, groups and roles

Besides the web interface, users can act on the command line with `--as USER` and the
permissions of their role. Without `--as`, the operator acts on the server with all permissions
(whoever can read the database has them anyway).

| Role | may additionally |
|---|---|
| **User** | create and revoke their own keys for their quotas, see their usage |
| **Group manager** (`lecturer`) | create groups and add people, assign quotas to groups and people (with usage times and models), create keys without a quota, revoke keys that run against their quotas, see the usage of their quotas per person |
| **Administrator** | create and block users and make them group managers or administrators, maintain the schedule, create super keys, see and revoke all keys of users and group managers, `/omega/status`, audit log, delete old metadata |

The roles build on each other. With `profile = "university"`, the group manager is called
"Lecturer" in the interface and in mails (see "Languages"). The first administrator is set in the
configuration (`first_admin`); administrators appoint all further ones. The last administrator
can neither be demoted nor blocked.

```sh
# Administrator: create accounts in advance (otherwise at registration) and assign roles
omega-proxy --as admin user add lea --role lecturer --email lea@example.org
omega-proxy --as admin user block mueller     # keys are rejected immediately
omega-proxy --as admin user deactivate meier  # for example because the person has left

# Group manager: group, members (even without an account), quota
omega-proxy --as lea group create ai-team
omega-proxy --as lea group add ai-team mueller meier schmidt
omega-proxy --as lea quota create ai-team --group ai-team --tokens-day 20000

# User: key for an assigned quota
omega-proxy --as mueller quota list
omega-proxy --as mueller key create laptop --quota 1
```

- Group members are added by user name. Someone without an account becomes a member as soon as
  the account exists; with `[mail]` and a directory, the person gets an invitation at the address
  from the directory.
- Blocked and deactivated users are rejected with their keys (401).
- With `[ldap]` the proxy compares the accounts with the directory once a day: if a person is
  missing there, their account is deactivated — sign-in, sessions and keys then fail. Once they
  are back in the directory, the next comparison reactivates the account; an account deactivated
  by hand is reactivated only by an administrator (`user activate`). If more than half of the
  checked accounts are missing at once, the comparison changes nothing and reports an error in
  the directory. The comparison does not check administrators and `first_admin`, so that nobody
  locks themselves out. `omega-proxy --as admin ldap reconcile` compares right away.
- A group quota applies only as long as the key's owner is a member; afterwards the key gets 403.

## Quotas

A quota controls how much someone may use the system. A group manager assigns it to a group or a
person; keys are charged against a quota. A key without a quota is unlimited (only group managers
and administrators). The quota of an existing key can be removed only by its owner (group manager
or above) or by the operator on the command line; group managers may only set other people's
keys to their own quotas. A quota without any limits acts as unlimited and therefore must not be
assigned to someone else's key.

**With a retention period, a quota is valid for at most twelve months from its creation:** without
`--until` it ends on the day twelve months later, a later end is rejected. Systems in continuous
operation get a key without a quota. This way no quota needs usage data older than the retention
period of 13 months (see below). Quotas that are valid for longer end at startup no later than
twelve months after their creation. Without a retention period there is no maximum duration.

**The limits of a group quota apply per member:** with 20,000 tokens per day, every member has
20,000, not all of them together. Several keys of the same person share their share. With
`--shared` ("shared by the group" in the interface) they apply to all members together; usage is
then additionally counted per person so that it stays visible.

```sh
# Team: 20,000 tokens per day, 60 requests per hour, only on weekdays 8–18,
# only two models, until mid-February
omega-proxy --as lea quota create ai-team --group ai-team \
  --tokens-day 20000 --requests-hour 60 \
  --weekly mon-fri --time 08:00-18:00 --until 2027-02-15 \
  --models ollama/qwen3:0.6b,vllm/qwen2.5-0.5b

omega-proxy --as lea quota list
omega-proxy --as lea quota show 1     # usage per person and period
omega-proxy --as lea quota remove 1   # only without assigned keys
```

- Limits: `--tokens-{hour,day,week,month,total}` and `--requests-{hour,day,week,month,total}`.
  The periods are calendar periods in local time: a daily quota starts anew at midnight, a weekly
  one on Monday.
- `--from`/`--until` limit the validity, `--weekly`/`--time` the usage times, `--models` the
  models.
- Accounting: a request may start as long as the quota is not exhausted. It counts at the start;
  if it does not reach the engine (model unknown or not loadable, or the client aborts while the
  request is in the queue), it is credited back. Its tokens are booked after the response. The
  last request can therefore exceed a token quota slightly.
- Aborts: if the client does not receive the complete response (aborted by the client or a broken
  connection to the engine), the request counts. Its input tokens count as far as the engine has
  reported them by then (usually only at the end). The proxy estimates the output tokens from the
  streamed chunks that already reached the client (one chunk counts as one token), or takes the
  reported number if it is higher. The row in `usage` is then marked as `aborted`.
- Tokens come from `usage` (OpenAI format; with streaming the proxy always requests it —
  clients cannot turn off `stream_options.include_usage`, not even with `stream` values such as
  `"true"` or `1`), from `prompt_eval_count`/`eval_count` (Ollama) and from
  `tokens_evaluated`/`tokens_predicted` (llama-server's own endpoints such as `/completion`).
- If `usage` is missing from the response entirely (an engine ignores `include_usage`), the input
  tokens are not booked; for streamed responses the proxy estimates the output tokens as for an
  abort. The request itself counts.
- Responses: 429 when the quota is exhausted (with the time from which it works again), 403
  outside the validity or usage times and for models that are not permitted.
- Only requests to a model count; model lists and `/api/show` do not.

### Storage of usage data

- `usage`: one row per request (time, key, quota, engine, model, path, status, tokens, duration),
  without contents; only for the current day.
- `usage_summary`: shortly after midnight the proxy summarises the requests of the past days per
  day, key, person, quota, engine and model (requests, of which answered and aborted, tokens of
  request and response, duration) and deletes the individual rows. Once a week lies entirely
  before the last 30 days, its days become one week; the 30 days of the usage page thus stay
  accurate to the day. A week ends at the end of the month at the latest, so that monthly
  overviews and top lists stay accurate. At startup the proxy catches up on anything left over.
  Top list, model shares and the GDPR report read individual rows and summaries.
- `usage_waits`: the waiting times of summarised requests per hour, without people: count, sum,
  minimum and maximum exactly, the distribution rounded to two digits (median accurate to about
  5 %).
- `usage_counters`: requests and tokens per key and per quota and person for every period
  (`hour:2026-11-20T12`, `day:2026-11-20`, `week:2026-W47`, `month:2026-11`, `total`). Requests are
  checked against these counters; checking and counting happen in one transaction so that
  concurrent requests do not jointly exceed a limit.
- `usage_months`: one overview per past month for the usage page, without people: requests and
  tokens per day and per hour, waiting times and model shares. The proxy checks at startup and
  every night after that whether a month is missing; so the previous month's overview is created
  shortly after midnight on the first, and months in which it was not running are caught up. The
  top list of people for a month still comes from `usage` and `usage_summary` and disappears once
  these are deleted for that month.
- **Retention period** (only with `expire_usage = true` under `[privacy]`, otherwise the proxy
  deletes nothing by itself): at least once an hour the proxy deletes what is older than
  13 months: individual rows, summaries and the counters of keys and quotas for earlier periods;
  in addition all counters of quotas that expired before that and of keys that were revoked
  before that. The system counters, the waiting times per hour and the monthly overviews contain
  no people and remain.
- `omega-proxy usage prune --older-than-days N` deletes old individual rows and summaries that
  start before that. The counters, and with them the quota balances, are kept, as are the waiting
  times per hour and the monthly overviews.

## Recording for debugging

Requests and responses are never stored as a rule. As an exception, a user can have the next N
requests of one of their **own** keys recorded together with the responses:

```sh
omega-proxy --as mueller recording start 12 --count 40   # key 12, at most 100, at most 7 days
omega-proxy --as mueller key list                          # "recording: 23 of 40 left"
omega-proxy --as mueller recording stop 12                 # stop early
omega-proxy --as mueller recording list
omega-proxy --as mueller recording download 7 --out recording.jsonl
```

- The recording ends when N is reached, the user stops it or the maximum duration expires.
  Concurrent requests never produce more than N entries.
- Every entry (time, model, endpoint, status, abort, original request, response) is encrypted
  (XChaCha20-Poly1305). Every recording has its own key, stored in the database encrypted with the
  master key from `recording.key_file`. The proxy creates the master key on the first start; it
  does not belong in a backup next to the database.
- The proxy assembles streamed responses (`content`, for reasoning models `thinking`, plus the last
  chunk with the token counts). Request and response are each limited to `max_entry_kb`; longer
  ones are truncated and marked as `truncated`.
- At the end the recording is available for `ready_secs` (one hour). The owner receives a
  notification without contents, with a link; without mail it stays in the outbox
  (`omega-proxy --as ADMIN outbox list`).
- Only the key's owner may download it — not group managers, administrators or the operator. Ten
  minutes after the first complete download in the interface, entries and key are deleted (in
  case the download did not arrive after all), immediately on the command line, otherwise when
  the period expires. If the download aborts, the recording stays for another attempt.
- Start, end, availability, download and deletion are in the audit log, contents never.

## Super keys

Super keys (`omega-proxy key create NAME --super`) may always be used: they have no quota and
bypass model restrictions, exclusive use (groups) and model windows. If they lack room, they evict
even pinned models if necessary, but only when unpinned ones are not enough; the proxy loads the
pinned model again by itself afterwards. Their usage is counted on the key. If an administrator
loses the role, the proxy revokes all of their super keys; this is recorded with the number in
the audit log, and they do not come back if the role is later restored.

## Uncensored models

For research and security testing, models without content filters can be enabled, for example
for red teams in agreed and authorised penetration tests. The operator decides what they may be
used for; the proxy separates them from the other models, requires a purpose and records
everything in the audit log.

- **Marking:** administrators mark models as uncensored on the "Uncensored" page (under "Machines
  & models"). They carry a dark red "uncensored" label everywhere, as do the keys and quotas for
  them.
- **Separate keys:** uncensored models can be reached only with an uncensored key, and an
  uncensored key reaches only them — for requests, `/api/show` and in all model lists. Normal keys
  get the same response for an uncensored model as for one that is not permitted. Super keys may
  do everything as always. If a model is marked later, normal keys can no longer reach it
  immediately, even if it is listed in a normal quota.
- **Permission for group managers:** on the same page, administrators allow individual group
  managers to create uncensored quotas and their own uncensored keys. If the permission is
  withdrawn, their quotas remain valid; but they cannot create new ones, and their own uncensored
  keys (without a quota or on their own quota) stop working immediately.
- **Quotas:** an uncensored quota permits only uncensored models, a normal one none. Whoever
  creates one sees the notice and gives the reason; it is recorded in the audit log and in the
  mail to the people the quota is assigned to.
- **Keys:** against an assigned uncensored quota, everyone creates their own uncensored key, after
  the notice and with confirmation by passkey or authenticator app; whoever has neither sets one
  up first. Administrators and group managers with permission can also create their own
  uncensored keys without a quota, with a purpose; group managers confirm this as well,
  administrators do not. Uncensored keys exist only for oneself, never for others. Users and group
  managers get a mail after creating one (`uncensored-key.txt`) saying that the key may only be
  used for the stated purpose. A key never changes its kind: an uncensored key only goes to
  uncensored quotas, a normal one only to normal ones.
- **Visibility:** uncensored models are visible to administrators, group managers with permission
  and anyone with a currently valid uncensored quota. For everyone else they are missing from the
  lists in the interface; the public schedule never names them.
- Marking, permissions, quotas and keys, including purpose and kind of confirmation, are in the
  audit log, as are failed confirmations. Failed attempts count as for sign-in.

## Model catalog

The "Model catalog" page (administration) shows for every offered model what it understands as
**input** (text, image, video, audio), what it produces as **output** (text, embedding, relevance,
image, audio) and what it is meant for (**purpose**, one short sentence of up to 120 characters per
language; if a language is missing, the text in the installation language is used).
Everyone signed in sees this under "Endpoints" on the API keys page: the modalities as icons
(input on the left, output on the right), the purpose below the name and filters such as
"Understand images" or "Embeddings". Clients find it in `GET /openai-api/v1/models`.

The engines suggest input and output; the proxy asks about new models once a minute, "Detect all
again" asks about all of them right away:

| Engine | Source | When |
|---|---|---|
| Ollama | `capabilities` from `/api/show` (`vision` → image, `audio` → audio, `embedding` → embedding) | without loading the model |
| llama.cpp | `modalities` from `/props?model=…` (`vision`, `audio`) | only while the model is loaded; otherwise the router might load it to answer |
| vLLM | The agent reads the model's `config.json` (`architectures`, `vision_config`, `audio_config`) and recognises embedding models by `--task embed` or `--runner pooling`, rerankers by `--task score` or a `…ForSequenceClassification` architecture | once the file exists: in the model directory if the command names a path, otherwise in the Hugging Face cache (`HF_HUB_CACHE`, `HF_HOME/hub`, `~/.cache/huggingface/hub`) |

- "Edit" opens a dialog with input, output and one field per language for the purpose. What an
  administrator sets there applies instead of the detection ("by hand"); a green
  dot shows what the engine detected. If the selection matches the detection or is reset, the
  detection applies again, and later detections take effect.
- Without detection (older Ollama, a llama.cpp model that has never been loaded, vLLM in a
  container or an older agent) the model is shown as "unknown" until someone enters the
  modalities by hand.
- For vLLM the proxy goes by the architectures: Qwen2/2.5/3-VL, LLaVA-OneVision, InternVL and
  similar ones also understand video, Whisper only audio. If an instance is restricted with
  `--limit-mm-per-prompt`, the proxy does not see that; adjust it by hand.
- **Relevance** is the output of a reranker: it receives a query and documents as text and returns
  a score per document for how well it fits. It is addressed via the engine's endpoint (such as
  `/llamacpp/v1/rerank`), not via `/openai-api/v1`, because the OpenAI API has none for it.
  llama.cpp does not reveal in `/props` whether it runs with `--reranking`; enter such models by
  hand.
- Changes are in the audit log (`model.info`).

## Schedule

Pins, exclusive use and model windows are kept in one shared schedule. Every entry applies
permanently, from–until or weekly (`--weekly mon,wed --time 08:00-11:15`, also across midnight
such as `22:00-02:00`, all day without `--time`); weekly entries can be limited to a period with
`--from`/`--until`. `--every 2` repeats only every second week, counted from the week of `--from`
(for fortnightly appointments). Every entry remembers who created it; in the interface you can
edit your own entries.

**Pin:** the model is guaranteed to be in memory. The proxy loads it itself, already
`pin_preload_secs` before the start, and never evicts it; if a request lacks room because of it,
the proxy switches to another machine or lets it wait.

**Exclusive:** only the listed keys may use the system; all others get 403 with the end of the
reservation and the note. Model lists remain available.

**Model window:** only the listed models are available; requests to other models get 403.

**Super keys** may do everything despite exclusive use and model windows (see above).

```sh
# Pin: permanent, once, weekly within a period
omega-proxy schedule pin vllm/qwen2.5-0.5b --note "Intranet chatbot"
omega-proxy schedule pin ollama/qwen3:0.6b --node gpu1 --from "2026-11-24 08:00" --until "2026-11-24 12:00"
omega-proxy schedule pin llamacpp/qwen3-0.6b --weekly mon,wed --time 08:00-11:15 \
  --from 2026-10-01 --until 2027-02-15 --note "AI workshop"

# Training: only the group ai-team and lea
omega-proxy schedule exclusive --groups ai-team --users lea --from "2027-02-03 09:00" \
  --until "2027-02-03 11:00" --note "AI training"

# On Tuesdays only these two models
omega-proxy schedule window --models ollama/qwen3:0.6b,vllm/qwen2.5-0.5b --weekly tue --time 14:00-17:30

omega-proxy schedule list
omega-proxy schedule remove <id>
```

- Times: `"YYYY-MM-DD HH:MM"`, `"YYYY-MM-DD"` (start of the day) or relative (`+30s`, `+10m`,
  `+2h`, `+7d`), in the server's time zone. Weekdays: `mon,tue,wed,thu,fri,sat,sun`, also
  `mon-fri`; the German abbreviations `mo,di,mi,do,fr,sa,so` work as well.
- `--node` is needed only for pins, and only if several machines offer the model.
- When an entry is created, the proxy checks the whole schedule and rejects the entry, naming the
  time and the entries involved, if
  - the models pinned at the same time on a machine do not fit into its memory,
  - two exclusive entries or two model windows overlap,
  - a pinned model would not be available in a model window.
- The running proxy rereads the schedule every 5 s; no restart is needed.
- `/omega/status` shows the pinned models per machine and `pinned` for every loaded model.
- Exclusive use applies to groups (`--groups`), people (`--users`) and individual keys
  (`--keys`).
- Administrators maintain the schedule.

## Taking machines out of the pool

A machine outside the pool gets no new requests, and the proxy loads nothing there. Running
requests finish normally; then the proxy unloads the models so that the machine is free. Pins on
the machine are suspended meanwhile; models that only this machine offers are answered with 503
and the reason, and they are missing from the model lists.

- **Immediately**, until it is taken back: on "Machines & models" or
  `omega-proxy --as admin pool out gpu1 --reason "Driver update"`, back with `pool in gpu1`,
  overview with `pool list`. This survives a restart of the proxy.
- **Planned** as maintenance in the schedule, once or weekly:
  `omega-proxy --as admin schedule maintenance gpu2 --from "2027-03-02 07:00" --until "2027-03-02 09:00"`.
  The proxy rejects pins on the machine that fall into the maintenance, as well as maintenance
  over existing pins.

## Mail

With `[mail]` in the configuration, the proxy sends mail through an SMTP server: a relay that
accepts the machine without authentication, or a mail provider with authentication:

```toml
[mail]
smtp_server = "smtp.example.org"
encryption = "starttls"   # "none" | "opportunistic" | "starttls" | "tls"
username = "proxy@example.org"
password_file = "/etc/omega/smtp-password"   # only the password; root:omega, 0640
from = "Omega AI Proxy <proxy@example.org>"
```

- `encryption`: `"starttls"` requires STARTTLS and aborts otherwise (port 587), `"tls"` encrypts
  from the start (port 465). `"opportunistic"` uses STARTTLS only if the server offers it; anyone
  who can interfere with the connection can force plain text that way. If unset, the deprecated
  `starttls` applies (`true` like `"opportunistic"`, `false` like `"none"`), without either
  `"opportunistic"`. Without `smtp_port`: 465 for `"tls"`, 587 for `"starttls"`, otherwise 25.
- `username` with `password_file` (or `password`): authentication at the server, only with
  `"starttls"` or `"tls"`, otherwise the proxy does not start. It reads the file at startup; a
  trailing line break is not part of the password.
- Try it with `omega-proxy mail test ADDRESS`; the mail names server, port and encryption.

Every mail goes into the outbox first; a background service sends it immediately and retries on
errors with growing intervals up to eight times. Sent mails are deleted after 30 days. Mails that
do not go out are shown in the outbox on the "Audit log" page and by `omega-proxy outbox list`,
with the last error.

| Template | When |
|---|---|
| `magic-link.txt` | sign-in link requested ("Link by mail" on the sign-in page) |
| `confirm-email.txt` | local registration with `auth.verify_email`: link to confirm the address (in the language in which the person registers) |
| `registered.txt` | registration completed (passkey or app and recovery codes set up) |
| `security.txt` | passkey or authenticator app added or removed, new recovery codes, sign-in set up again or reset by administrators |
| `group-added.txt` | added to a group, with an account |
| `group-invite.txt` | added to a group, still without an account: request to sign in (address from the directory) |
| `quota-granted.txt` | quota assigned to the person or their group (to all members with an account) |
| `recording-ready.txt` | recording for debugging is available |
| `uncensored-key.txt` | a user or group manager has created an uncensored key: notice about the permitted purpose |

- The templates are stored per language in `mail.templates/<language>/` (in the Debian package
  `/var/lib/omega/mail/de/` and `…/en/`). Every mail goes out in the recipient's language (see
  "Languages"), invitations to people without an account in that of the installation. At startup
  the proxy creates missing templates with the default text; edited ones are kept on updates and
  apply without a restart. To get the default text back, delete the file and restart (or run
  `omega-proxy mail templates`). German templates directly in `mail.templates` from earlier
  versions still apply as long as there are none under `de/`.
- Structure: lines starting with `#` are comments and name the placeholders, then
  `Subject: …` (or `Betreff: …`), an empty line and the text. Placeholders are written in `{{…}}`;
  `{{url}}` (the interface) is always available. If the subject line is missing, the proxy uses
  the default text and writes a warning to the log.
- Editing in the Debian package: `sudo -u omega nano /var/lib/omega/mail/en/group-invite.txt`.
- During registration there are no individual notices per passkey or app, but one confirmation at
  the end with everything that has been set up.
- Magic link: the link is valid for 15 minutes and once; for the same account there is at most one
  per minute. The token is behind `#`, so that it does not end up in logs and the link scanners of
  mail systems do not use it up when fetching. Without sign-in set up, the link too leads to
  registration first. Such mails appear in the outbox without text; the text is deleted after
  sending.
- Without `[mail]` the mails stay in the outbox; `magic_link` and `verify_email` in `[auth]`
  require `[mail]`.

```sh
sudo -u omega omega-proxy -c /etc/omega/config.toml mail test me@example.org
sudo -u omega omega-proxy -c /etc/omega/config.toml outbox list
```

## GDPR: access and erasure

Administrators find both in the interface under "GDPR", on the command line under
`omega-proxy --as admin gdpr`.

- **Data access report** (Art. 15): a printable HTML page without scripts and external sources,
  with everything the proxy stores about the person: account, groups, quotas, keys, sessions,
  every request with its metadata, counters, recordings (metadata), schedule, audit log and
  notifications. Names and email addresses of other people are redacted, notes of other people's
  schedule entries are left out. Every report is recorded in the audit log.
  `omega-proxy --as admin gdpr report anna > report-anna.html`
- **Erasure** (Art. 17): deletes the person's account, keys, sessions, requests, counters,
  recordings, memberships and notifications. Groups and quotas that they manage for others pass to
  the person who deletes; in the audit log, name and email are replaced by "[deleted person]";
  they are removed from exclusive schedule entries. The interface asks twice (yes/no, then the
  word DELETE), the API requires `{"confirm": "DELETE"}` (or `"LÖSCHEN"`). Administrators cannot
  be deleted.
  `omega-proxy --as admin gdpr delete anna --confirm LÖSCHEN`

## Web interface

At `http://server:8000/omega/` (a browser on `/` is redirected there; Ollama clients still get the
Ollama API on `/`). Pages: overview, API keys with recording, account, groups and quotas, machines
and models, model catalog, schedule, users, audit log with deletion of old metadata and outbox, public dashboard
with the read-only schedule. The navigation depends on the role.

- HTML, CSS, JavaScript and the fonts (IBM Plex, SIL Open Font License) are embedded in the
  program. A content security policy allows the browser to send requests only to the proxy itself.
- "Applications" generates configurations for Open WebUI, Continue, Aider, opencode, LibreChat,
  Python (OpenAI SDK) and curl: choose the application and the model, then view, copy or download
  the file. All of them talk to `/openai-api/v1`; the file contains a placeholder instead of the
  key.
- The sign-in page offers what `auth.methods` permits (see below), plus recovery codes as soon as
  passkey or authenticator app are permitted.
- The session is kept in an HttpOnly cookie (`SameSite=Strict`, behind HTTPS
  `secure_cookie = true`); changes additionally need the header `X-Omega-CSRF`.

```toml
[ui]
session_days = 7
secure_cookie = false    # turn on behind an HTTPS reverse proxy
subtitle = "Example Ltd"  # line below "Omega AI Proxy"; none without a value
```

### Sign-in and registration

```toml
[auth]
methods = ["passkey", "totp", "magic_link", "password"]
registration = "local"     # "ldap" | "local" | "none"
verify_email = true        # only with "local", requires [mail]
min_password_length = 10
```

- `methods`: what the sign-in page offers. With `"password"`, the password alone is enough;
  passkey and app are then optional. Without `"password"`, the password serves only for the first
  sign-in (registration, initial password, after a reset by an administrator): whoever has not
  set anything up yet gets a session in which they set up a passkey or app and download the
  recovery codes; whoever has already set something up cannot get in with the password. If
  `methods` permits neither passkey nor app, there is nothing to set up.
- `totp_password`: with the authenticator app you sign in with password and code, because the
  six-digit code alone could be guessed when spread over many accounts. The code is checked
  first, then the password (your own or the one from the directory). Whoever has no password of
  their own yet (for example after setting up through a sign-in link) signs in with a passkey or
  link and sets one under "Account & security". Passkeys need no password. Without a value this
  is on, unless `[ldap]` is unencrypted (`encryption = "none"`): then every sign-in would send the
  password in plain text to the directory, so the code alone is enough and the password crosses
  the network only once, at registration. `totp_password = false` makes this the rule always;
  then better encourage passkeys.
- Passwords: the proxy checks accounts with their own password in the database (Argon2 with its
  own salt per password) itself, LDAP checks all others. You change your own password under
  "Account & security" with the current one; afterwards the other sessions end. Administrators set
  initial passwords when creating accounts or with `omega-proxy user password NAME` (standard
  input); if someone else sets the password, all of the person's sessions end.
- `registration = "ldap"`: whoever signs in for the first time with the password from the
  directory is registered (email from the directory). Requires `[ldap]`.
- `registration = "local"`: "Register" on the sign-in page with user name, email address and the
  password twice. As long as `first_admin` has not registered, only `first_admin` may register. An
  account created by an administrator, never used and without a password, is taken over by
  whoever registers with its name and stored address; without a stored address it cannot be taken
  over. Every address belongs to at most one account. Names need at least 3 characters including a
  letter; names of system actors (`system`, `cli` …) and words of the audit log (`key`, `quota`,
  `group` …) are reserved, also for accounts created by administrators.
- `verify_email = true`: the account is created only when the person opens the link from the
  mail (template `confirm-email.txt`) and enters their password again; it is valid for 24 hours. Until then name and address stay
  free; unconfirmed registrations expire by themselves.
- `registration = "none"`: only administrators create accounts.
- Without `[auth]` the earlier behaviour applies: passkey and app, magic link with `[mail]`,
  registration through `[ldap]` if present. The deprecated `ui.password_login = true` adds
  `"password"` to `methods` as long as `methods` is not set.
- At startup the proxy checks whether the settings fit together (for example `magic_link` without
  `[mail]`) and otherwise does not start.
- The daily LDAP comparison checks only accounts that come from the directory and deactivates
  those no longer listed there. If more than half are missing, it changes nothing and warns in
  the log (usually the service account lost a read permission or `base_dn`/`user_filter` no
  longer fit). Accounts it deactivated are reactivated as soon as the directory lists them again
  or the person signs in there; accounts deactivated by hand stay deactivated.

Try it with three simulated machines: `tests/multispark/start.sh --demo && tests/multispark/demo.sh`,
then `http://127.0.0.1:8000/omega/` with `admin`, `dozent` or `student` (password `1234`); in demo
mode local registration is enabled and the texts are those of the university mode. Render test of
all pages and workflows: `cd tests/ui && npm install && npm test`.

## Languages

The interface, mails, error messages of the API and of the inference endpoints, and the GDPR
report are available in German and English.

- **Installation:** `language` at the top of the configuration (`"de"` or `"en"`). If unset, the
  system language applies as for the command line; as a service, that is the locale systemd gives
  it (usually from `/etc/locale.conf` or `/etc/default/locale`), English without one. To be sure,
  set `language`; `omega-proxy init` and the package configuration do so. It applies on the sign-in page, for everyone who has not chosen their own language, for
  invitations to people without an account, and in the running service (`serve`) for the log, the
  audit log and engine events. `omega-proxy init` suggests the system language.
- **Command line:** all commands except `serve` speak the system language: German if `LC_ALL`,
  `LC_MESSAGES` or `LANG` starts with `de`, otherwise English. This applies to the help
  (`--help`), output, messages and what they write to the audit log. Only messages from clap
  itself, such as about unknown arguments, stay in English.
- **Every person** chooses their own language or "Installation default" under "Account &
  security"; stored in `users.language`, via the API `PUT /me/language {"language": "en"}` (`null`
  for the default). It applies to the interface, mails to the person and messages to their
  programs (for example "quota exhausted" through their API keys).
- Before signing in, the language can be switched at the bottom of the sign-in page; the browser
  remembers it.
- All texts are stored per language in one file: `proxy/lang/de.json` and `proxy/lang/en.json`
  (key → text, placeholders in `{…}`, quantities as `….one`/`….other`). A test checks that all
  languages have the same keys and placeholders. The interface loads them from
  `/omega/assets/lang-<code>.json`.
- The management API answers in the language from `Accept-Language`, otherwise in that of the
  installation.
- **Wording:** the texts are neutral; the role for managing groups and quotas is called
  "Gruppenleiter" or "Group manager" (internally still `lecturer`). With `profile = "university"`
  at the top of the configuration, the texts for a university apply: role "Lecturer", area
  "Teaching", the university's directory and login. They are in
  `proxy/lang/<code>.university.json` (only the keys that differ) and, for invitation, quota and
  registration, in `proxy/mail/university/<code>/`. Mail templates already created in the
  `mail.templates` directory stay as they are.
- Another language: create `proxy/lang/<code>.json` with all keys, add it to `SOURCES` in
  `proxy/src/i18n.rs` and add the mail templates under `proxy/mail/<code>/` (`per_lang!` in
  `proxy/src/mail.rs`).
- **Log and audit log** are written in the language of the installation, even when someone acts
  in another language; their texts are in the code with `l!("…", "…")`. Older audit log entries
  stay in the language they were written in.
- **Agent and setup:** `omega-agent` and the wizards `omega-proxy init` and `omega-agent init`
  speak the system language; for the agent, `language` in `agent.toml` takes precedence.
- The interface translates stored reasons at the end of recordings.

## Management API

All management functions are also available as a JSON API under `/omega/api`, with the same
permissions as on the command line. Authentication uses a **session**, not an API key: API keys
live in scripts and applications and should not be usable for management. Besides signing in
through the web interface, you can create sessions on the command line:

```sh
omega-proxy --as lea session create --days 30   # the token is shown only once
curl -H "Authorization: Bearer omega-session-…" http://server:8000/omega/api/me
```

| Endpoint | Purpose |
|---|---|
| `GET /public/dashboard` | public dashboard of the last 24 hours and the loaded models with their use (`nodes`), without sign-in |
| `GET /public/schedule` | read-only schedule, without sign-in |
| `GET /public/usage?days=30` | requests and tokens of all users per day, without sign-in (public "Usage" view) |
| `GET /me` | personal dashboard (depending on the role with management and system), plus `language`, `language_setting`, `install_language` and `languages` |
| `PUT /me/theme {"theme"}`, `PUT /me/language {"language"}` | appearance (`light`, `dark`) and language (`de`, `en` or `null` for that of the installation) |
| `GET, POST /users`, `PATCH /users/{name}` | users (administrators) |
| `GET, POST /groups`, `GET, DELETE /groups/{name}`, `POST /groups/{name}/members`, `DELETE /groups/{name}/members/{user}` | groups |
| `GET, POST /keys`, `DELETE /keys/{id}`, `PUT /keys/{id}/quota` | keys; an uncensored key with `"uncensored": true`, `"purpose"` and, for users and group managers, `"confirm": {"code": "123456"}` or `{"id", "credential"}` from `POST /me/confirm/passkey` |
| `POST /me/confirm/passkey` | start a confirmation with a passkey (challenge for `confirm`) |
| `GET /uncensored`, `PUT /uncensored/models {"model", "uncensored"}`, `PUT /uncensored/lecturers/{name} {"uncensored"}` | uncensored models and permission for group managers (administrators) |
| `GET /models` | offered models with machines, memory, `input`, `output` and `purpose` in the language of the request (everyone signed in) |
| `GET /catalog`, `PUT /catalog {"model", "input", "output", "purposes": {"de": "…", "en": "…"}}`, `POST /catalog/detect` | model catalog: with detection (`detected`), `manual` and the purpose per language (`purposes`); `input` and `output` both `null` means the detection applies (administrators) |
| `GET, POST /quotas`, `GET, DELETE /quotas/{id}` | quotas; uncensored with `"uncensored": true, "purpose": "…"` |
| `GET, POST /schedule`, `PUT, DELETE /schedule/{id}` | schedule (administrators; change only their own entries) |
| `GET, POST /recordings`, `POST /recordings/stop`, `GET /recordings/{id}/download` | recordings (owner only) |
| `GET /sessions`, `DELETE /sessions/{id}` | your own sessions |
| `POST /me/password {"password", "current"}` | change your own password (`current` is the existing one) |
| `POST /login/register {"username", "email", "password"}`, `POST /login/confirm {"token", "password"}` | local registration and its confirmation by mail, without sign-in |
| `GET /status`, `GET /audit`, `GET /outbox`, `POST /usage/prune` | operations (administrators) |
| `GET /audit?limit=100&offset=0&q=…` | audit log in pages, newest first; `q` searches who, action and details |
| `GET /usage/daily?days=30` | requests and tokens of all users per day, for the usage page (administrators) |
| `GET /usage/top?days=30&limit=10` | top users by requests and tokens, for the usage page (administrators) |
| `GET /usage/wait?days=30` | waiting time in the queue (minimum, maximum, average, median in ms), in total and separately for loading the model and waiting for other requests, for the usage page (administrators) |
| `GET /usage/hourly?days=30` | requests, tokens and waiting time (minimum, median, average, maximum) per hour and day, for the detailed view of the usage page (administrators) |
| `GET /usage/months` | the months with a monthly overview, latest first (administrators) |
| `GET /usage/months/{YYYY-MM}` | monthly overview: `days`, `wait`, `models`, `hourly` as above over the whole month, plus `top` as long as the month's individual rows or summaries exist, otherwise `null` (administrators) |
| `POST /nodes/{name}/pool {"in_pool": false, "reason": "…"}` | take a machine out of the pool or back in (administrators) |
| `GET /gdpr/{username}/report`, `POST /gdpr/{username}/delete {"confirm": "DELETE"}` | GDPR report (HTML) and erasure (administrators); the word in any language counts as confirmation (`LÖSCHEN`, `DELETE`) |

Errors come as `{"error": "…"}` with 400 (invalid), 403 (not permitted) or 404 (not found), in the
language from `Accept-Language`. The inputs correspond to the command-line options, e.g.
`POST /quotas {"name": "ai-team", "group": "ai-team", "tokens": {"day": 20000}, "weekly": "mon-fri", "time": "08:00-18:00"}`
or `POST /schedule {"kind": "pin", "model": "vllm/qwen2.5-0.5b", "until": "+2h"}`.

## Dashboards

- **Public:** three views, switched with buttons at the top: **Utilisation** (`#/public`),
  **Usage** (`#/public/nutzung`) and **Schedule** (`#/public/kalender`). For utilisation the
  proxy records memory in use, loaded models, running and waiting requests per machine every
  `dashboard.sample_secs` (60 s) and counts requests and tokens per hour system-wide. Below, each
  machine lists its currently loaded models by name, as on the status page, with a traffic light
  per model: red while requests run, wait or the model loads; yellow if the last request was less
  than 5 minutes ago; green after that. Someone who just wants to try something sees which model
  answers without loading time and whether another model could displace one someone is using.
  Uncensored models appear without a name. Usage shows
  the same system counters as bars per day over the last 30 days, the same charts as the admin
  usage page. The schedule is the same calendar as in the management area, read-only. The public
  dashboard contains no personal data: for exclusive use, neither names nor the note appear in
  the public schedule, only how many people and keys are admitted. Groups are named, because
  groups are visible anyway. Samples are kept for `dashboard.retention_days` (90 days). The same
  buttons exist on the sign-in page; there they only switch the view without changing the address.
- **Personal (`/me`):** users see their keys and quotas with usage, group managers additionally
  their groups and the usage of their quotas per person, administrators additionally the whole
  system.
- **Usage (`#/usage`, administrators):** two bar charts over the last 30 days, one bar per day:
  the number of requests of all users and the number of tokens per day. Below that, key figures
  for the whole period (total requests and tokens, requests per day, busiest day) and the waiting
  time in the queue (shortest, longest, average, median; measured from entering the scheduler
  until the model was loaded and free), in total and separated by cause: loading the model
  (including unloading evicted models, even if another request triggered the loading) and waiting
  for other requests (busy models, minimum residence time, unknown memory). Per cause only
  requests that actually waited for it count; requests that gave up while waiting are left out.
  Below that, two horizontal bar charts side by side with the top 10 people: most requests and
  most tokens, each over the last 30 days. They are counted from the request metadata (keys
  without an owner are missing); the daily charts are aggregated system values without people,
  so the top list is reserved for administrators. At the top, two buttons switch between this
  simple view and the **detailed** one (`#/usage/detail`): three heatmaps for requests, tokens and
  waiting time, one column for each of the last 30 days and one row for each hour. High values
  glow bright orange, low ones are almost black, the value is in the tooltip. For the waiting time
  (loading and other requests together) you can switch between minimum, median, average and
  maximum; hours without a measured request stay empty.

## Prometheus metrics

With `[metrics]`, metrics in the Prometheus text format are available under `/metrics`. They are
fetched with a separate token, not with an API key; without `[metrics]` the endpoint answers 404.

```toml
[metrics]
token_file = "/etc/omega/metrics-token"   # only the token, at least 16 characters
```

```yaml
# prometheus.yml
scrape_configs:
  - job_name: omega
    scheme: https
    authorization:
      credentials_file: /etc/prometheus/omega-token
    static_configs:
      - targets: ["ai.example.org"]
```

People do not appear: labels are machine (`node`), engine, model, card and status, never keys,
users or quotas.

| Metric | Type | Content |
|---|---|---|
| `omega_node_in_pool{node}` | gauge | 1 in the pool, 0 taken out or in maintenance |
| `omega_node_budget_bytes{node}` | gauge | memory for models; missing as long as unknown |
| `omega_node_planned_bytes{node}` | gauge | loaded and loading models according to the proxy's bookkeeping |
| `omega_node_free_bytes{node}` | gauge | actually free according to the agent; missing without an agent |
| `omega_gpu_memory_total_bytes`, `omega_gpu_memory_used_bytes{node,gpu,name}` | gauge | per card according to the agent |
| `omega_model_loaded{node,engine,model,state}` | gauge | 1 per model on the machine (`loaded`, `loading`, `unloading`) |
| `omega_model_memory_bytes`, `omega_model_in_flight`, `omega_model_waiting`, `omega_model_pinned{node,engine,model}` | gauge | memory, running and waiting requests, pin |
| `omega_requests_total{engine,model,status}` | counter | requests to models by response status |
| `omega_requests_aborted_total{engine,model}` | counter | response not complete at the client |
| `omega_tokens_total{engine,model,kind}` | counter | tokens, `prompt` and `completion` |
| `omega_request_duration_seconds{engine,model}` | histogram | duration including waiting and streaming |
| `omega_request_wait_seconds{engine,model,reason}` | histogram | waiting in the scheduler: `load` (loading), `queue` (other requests) |
| `omega_model_loads_total{node,engine,model,result}` | counter | loads, `ok` or `failed` |
| `omega_model_load_duration_seconds{node,engine,model}` | histogram | duration of successful loads |
| `omega_model_unloads_total{node,engine,model}` | counter | unloaded models |
| `omega_mail_outbox{state}` | gauge | mails in the outbox: `pending`, `failed` |
| `omega_users`, `omega_api_keys` | gauge | accounts that may sign in; keys not revoked |
| `omega_build_info{version}`, `omega_start_time_seconds` | gauge | version and start of the proxy |

- Counters and histograms count since the start of the proxy; Prometheus recognises the restart
  from `omega_start_time_seconds` and `rate()` handles it.
- Requests are counted that the proxy passed on to an engine, as in the usage data; if the engine
  is not reachable, with status 502. Rejections before that (missing key, quota, schedule, model
  not loadable) do not count.
- Examples: throughput `sum by (model) (rate(omega_tokens_total{kind="completion"}[5m]))`,
  errors `sum by (status) (rate(omega_requests_total{status!~"2.."}[5m]))`, waiting time
  `histogram_quantile(0.9, sum by (le) (rate(omega_request_wait_seconds_bucket[15m])))`,
  failed mails `omega_mail_outbox{state="failed"} > 0`.

## Configuring the engines

The engines must not unload anything by themselves; the proxy decides that. It cannot set their
start parameters remotely, but it calculates the necessary values per machine (memory divided by
the smallest model) and checks during operation whether the engines comply:

```sh
omega-proxy --as admin engines
# gpu1:
#   ollama
#     OLLAMA_HOST=127.0.0.1:11434
#     OLLAMA_KEEP_ALIVE=-1
#     OLLAMA_MAX_LOADED_MODELS=6
#   llamacpp
#     llama-server --host 127.0.0.1 --port 8081 --models-dir <model directory> --no-models-autoload --models-max 6
```

- llama-server: the proxy checks router mode, `--no-models-autoload` and `--models-max` through
  `/props`.
- Ollama: if Ollama keeps a model only temporarily (missing `OLLAMA_KEEP_ALIVE=-1`), the proxy
  resets it to unlimited and reports this.
- If an engine unloads a model by itself, this appears as an event with a note in the status.
- `/omega/status` and `GET /omega/api/status` show problems and events.

## Model lists

`/api/tags`, `/api/ps`, `/v1/models`, `/llamacpp/models`, `/llamacpp/v1/models` and
`/vllm/v1/models` contain only the models the key may use right now: quota (validity, usage
times, models), model windows and exclusive use. `/api/show` too is available only for these
models. Super keys see everything.

## Behaviour in detail

- For native Ollama requests the proxy sets `keep_alive: -1`, and for streamed OpenAI requests it
  requests `stream_options.include_usage`. Otherwise the request stays unchanged.
- Ollama reads field names regardless of case (`Options` like `options`); the proxy rejects
  requests to Ollama with field names that are not lower case with 400. For llama.cpp, `model`
  and `autoload` do not belong in the query (400), otherwise llama-server would load bypassing the
  scheduler.
- Status requests without a key (`/`, `/api/version`) go to the engine without a body.
- The client's `Cookie` and `Accept-Encoding` are not passed to the engines.
- From Ollama, clients reach only inference, model information and lists: `/`,
  `/api/version`, `/api/tags`, `/api/ps`, `/api/show`, `/api/generate`, `/api/chat`,
  `/api/embed`, `/api/embeddings` and under `/v1/` `models`, `chat/completions`, `completions`,
  `embeddings`, `responses` and `messages`. Everything else (management such as `/api/pull`,
  account and cloud routes of newer versions) the proxy answers with 403, as well as
  `/llamacpp/models/load|unload`, `/llamacpp/slots` and the developer endpoints of vLLM.
  Methods other than GET, HEAD, POST and OPTIONS are rejected with 405.
- A model's memory requirement is the value from `model_memory_mb`, otherwise the value measured
  on the first load, otherwise an estimate from the file size. The difference at the agent is
  measured; Ollama's own figure (`/api/ps`) counts only without an agent, because it is too low
  (gemma4:31b on a DGX Spark: 28 GB reported, 40 GB in use).
- If Ollama reloads a model by itself because a request brings a different `num_ctx`, its figure
  in `/api/ps` changes. The proxy then scales the measurement in the same ratio and reports it
  under `events`. Remedy: set `OLLAMA_CONTEXT_LENGTH` to the clients' context.
- With an agent, the proxy loads only if afterwards, according to the agent, `min_free_mb` remains
  free, even if the budget allows more. Otherwise it evicts, waits or rejects. `/omega/status`
  shows the memory actually free as `free_mb`. Machines with unified memory (DGX Spark) come to a
  complete standstill when memory is full.
- Every `reconcile_secs` the proxy reconciles its bookkeeping with the engines, e.g. after a crash
  or when Ollama has unloaded a model by itself.
- A load with Ollama or llama.cpp takes at most `load_timeout_secs`; then the proxy aborts it and
  frees the machine for further loads. With vLLM, the agent limits the start itself via
  `startup_timeout_secs`.
- The proxy starts even if a machine is not reachable (e.g. without VPN). It listens immediately
  and then reconciles all machines at the same time. An unreachable machine gets no requests and
  is missing from the model lists until a later reconciliation reaches it again. Without
  `memory_total_mb` the proxy then fetches the memory from the agent; until then it loads nothing
  there. `/omega/status` shows `"budget_mb": null` meanwhile.
- On shutdown (SIGTERM, e.g. by systemd during an update, or Ctrl-C) the proxy accepts no new
  connections and lets running requests and streams finish, for at most 60 s. Then it aborts them
  before systemd kills it hard after 90 s. Tokens reported up to then are booked.

## vLLM and the agent

Which vLLM instances exist and how they are started is set in the configuration of the **agent**
(`agent.example.toml`), not in that of the proxy. The proxy can only start and stop instances by
name; whoever knows the agent token therefore cannot run arbitrary commands on the machine. The
proxy learns about the instances, with port and memory requirement, from the agent.

**Memory:** where the agent takes the memory from is set by `[memory] source` in its
configuration; if unset, it searches by itself and writes the source to the log at startup:

| Source | How | automatically if |
|---|---|---|
| `nvidia` | `nvidia-smi`, all GPUs together | it returns numbers (a DGX Spark reports none) |
| `amd` | sysfs of the amdgpu driver (`mem_info_vram_total`/`_used`), all cards together | there is a card with at least 4 GB of its own memory; smaller ones are usually APUs |
| `macos` | `sysctl hw.memsize` and `iogpu.wired_limit_mb`, `vm_stat` | the agent runs on macOS |
| `meminfo` | `/proc/meminfo` (MemTotal, MemAvailable) | otherwise |

- On a Mac, total is what the GPU may use: `iogpu.wired_limit_mb`, otherwise the macOS default
  (two thirds of memory, three quarters from 36 GB). Free is the smaller of this limit minus the
  wired memory (loaded models, kernel) and the available system memory. As used, the agent
  reports only the wired memory, and the free memory separately (`free_mb`): Metal puts the
  models there, and other programs hardly change it. This way the proxy measures a model
  correctly even when programs start or end meanwhile.
- The search skips AMD APUs with shared memory (such as Strix Halo) if their own area is below
  4 GB; then `/proc/meminfo` counts. If a large area is reserved for the GPU in the BIOS,
  `source = "amd"` fits.
- The agent does not measure Intel GPUs separately; integrated ones go through `/proc/meminfo`.
- Several cards: the agent reports each one individually (number, name, total, used) and the sum.
  With `gpus = [0, 1]` under `[memory]` only these cards count, for example if one is reserved for
  the desktop; if one of them is missing, the agent reports an error listing the existing ones. On
  the "Machines & models" page, below the bar of the models there is one bar per card, as wide as
  its memory and filled with what is in use there; `GET /omega/api/status` lists them under
  `gpus`. Ollama and llama.cpp decide themselves which model goes on which card (they split large
  models across several cards); the proxy plans for them with the sum. No extra margin per card is
  needed: a model's memory is measured through the agent on the first load, including the buffers
  on every card.
- vLLM instances get their cards in `agent.toml` (`gpus = [0, 1]`). The agent then sets
  `CUDA_VISIBLE_DEVICES` and `HIP_VISIBLE_DEVICES` and replaces `{gpus}` in the command (for
  example for `docker run --gpus "device={gpus}"`). The proxy distributes `memory_mb` evenly
  across the cards and loads only if every card has enough free; for that it first evicts
  instances on the same cards, not instances on other cards. If that is not enough, models of
  Ollama and llama.cpp whose location it does not know are counted too; before loading it checks
  again with the agent whether enough is free and otherwise reports which card lacks how much. If
  a request's waiting time runs out because of that, the response to the client also names the
  cards and the missing memory (503) instead of just "busy". If the model never fits, not even on
  an empty machine (its memory plus `min_free_mb` exceeds the machine, or its share per card
  exceeds the card), this also appears as `model.too_large` in the audit log and the journal:
  usually `memory_mb` in `agent.toml` is set too high.
- If a source is set, only it applies; if it does not work, the agent reports an error instead of
  silently taking another one.

The agent's interface (all with `Authorization: Bearer <token>`):

| Endpoint | Purpose |
|---|---|
| `GET /v1/memory` | total and used memory |
| `GET /v1/vllm` | instances with state (`stopped`, `starting`, `running`, `stopping`, `failed`) and, once the model's `config.json` can be found, `model` (`architectures`, `sub_configs`, `pooling`, `pooling_task`) for the [model catalog](#model-catalog) |
| `POST /v1/vllm/start` `{"name": …}` | start an instance; ready as soon as its `/health` answers |
| `POST /v1/vllm/stop` `{"name": …}` | stop an instance; answers when the process has ended |

- The agent starts every instance in its own process group and, when stopping, ends the whole
  group (SIGTERM, SIGKILL after 30 s), so that no child processes of vLLM occupy memory.
- If the start fails or an instance crashes, it is `failed`. Waiting requests get a short error
  message; the last lines of the log are in the instance's log file and in the agent's journal,
  not with the proxy's clients. The next request starts it again.
- On shutdown the agent stops all instances.
- If the proxy has to evict others for a model, it reserves the room for this model immediately.
  This way no other waiting request takes it, and nothing is loaded back and forth.

## Testing locally without a GPU

`tools/fake_vllm.py` behaves like `vllm serve` from the outside (load time, `/health`, OpenAI API
with streaming and `usage`, a child process like the EngineCore). In the agent configuration:

```toml
[[vllm]]
name = "qwen2.5-0.5b"
port = 8101
memory_mb = 600
command = ["python3", "-I", "tools/fake_vllm.py", "--model", "{name}", "--port", "{port}", "--startup-secs", "4"]
```

With `--fail` the start aborts with a simulated out-of-memory message.

## Contributing and security

How to contribute is described in [CONTRIBUTING.md](../CONTRIBUTING.md#english). Please report
security vulnerabilities privately as described in [SECURITY.md](../SECURITY.md#english), not as
a public issue.

## License

Omega AI Proxy is licensed under the MIT License (`LICENSE`). The bundled Rust crates are under
permissive licenses (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0 and others), the webauthn crates
under the MPL-2.0; they are used unchanged from crates.io. The IBM Plex fonts are under the SIL
Open Font License (`proxy/ui/fonts/OFL.txt`). `packaging/build-deb.sh` collects the license texts
of all crates with `tools/third_party_licenses.py` and puts them together with `LICENSE` as
`THIRD-PARTY-LICENSES` into `/usr/share/doc/omega-proxy` and `/usr/share/doc/omega-agent`.
