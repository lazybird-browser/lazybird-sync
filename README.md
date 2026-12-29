# Lazybird Sync

A small server that syncs bookmarks and history between your [Lazybird](https://github.com/lazybird-browser/lazybird)
browsers.

Made to be self-hosted.

Data is encrypted before it reaches the server, so the server has no visibility into what's being synced.

## Run the server

With Docker:

```sh
docker compose up -d
```

Without Docker, with [mise](https://mise.jdx.dev), which installs Rust:

```sh
mise trust
mise install
mise run build
./target/release/lazybird-sync
```

Without mise, install [Rust](https://rustup.rs) 1.100 or newer and run `cargo build --release`.

The server listens on `http://127.0.0.1:8675`. It does not do HTTPS.

To connect from other machines, put a reverse proxy such as [Caddy](https://caddyserver.com) or `tailscale serve` in front of it.

## Connect Lazybird

1. Open **Lazybird Sync** in the browser menu
2. Enter the URL of the server, and click **Connect**
3. Click **Copy Sync Code**, and save the code in a password manager
4. On each other machine, paste the sync code in place of the URL

Each user connects with the URL of the server and gets a separate account tied to a sync code. The sync code is the only key to the data.

Lost codes cannot be recovered, but each machine keeps its own bookmarks and history.

To delete your data from the server, click **Delete sync data** in Lazybird. This also disconnects the browser, and the sync code will stop working on all machines. Each machine keeps its own bookmarks and history.

If you lose a machine, delete the sync code and the data from the server and the re-connect with another machine. History and bookmarks will start syncing again.

## Settings

| Environment variable     | Default            | Effect                                                         |
| ------------------------ | ------------------ | -------------------------------------------------------------- |
| `DATABASE`               | `lazybird-sync.db` | Database file (SQLite)                                         |
| `LISTEN`                 | `127.0.0.1:8675`   | Address and port                                               |
| `SIGNUPS`                | `on`               | `off` refuses new accounts. Existing accounts continue to work |
| `HISTORY_RETENTION_DAYS` | `1825` (5 years)   | The server deletes older history. `0` keeps all history        |

If strangers can reach the server, set `SIGNUPS` to `off` after everybody has an account.

If somebody needs to rotate their sync code, set `SIGNUPS` back to `on` before after they delete their data so they can re-connect.

## Backups

All data is in one SQLite file. This command writes a complete copy, also while the server runs:

```sh
lazybird-sync backup /path/to/backup.db
```

With Docker:

```sh
docker compose exec sync lazybird-sync backup /data/backup.db
docker compose cp sync:/data/backup.db .
docker compose exec sync rm /data/backup.db
```

Do not copy the database file itself while the server is running, since the copy can miss the latest changes.

To restore a backup, stop the server, delete the `-wal` and `-shm` files, and put the backup in place of the database file.

## What the server can see

The server can see when a browser syncs and from which IP address, how many records it has, and how large they are.

It also sees which records are history and which are bookmarks. It cannot see URLs, titles or the sync code.

## Development

`mise run dev` runs the server. Before each commit, run `mise run fmt` and `mise run check`. `mise tasks` lists all
tasks.
