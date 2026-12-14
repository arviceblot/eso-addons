# Migrations

SeaORM migrations for the SQLite database. Run them from the repository root
with `-p migration` (a bare `cargo run` launches the GUI instead):

```sh
# Generate a new migration file
cargo run -p migration -- migrate generate MIGRATION_NAME

# Apply all pending migrations
cargo run -p migration -- up

# Apply the first 10 pending migrations
cargo run -p migration -- up -n 10

# Roll back the last applied migration
cargo run -p migration -- down

# Roll back the last 10 applied migrations
cargo run -p migration -- down -n 10

# Drop all tables and reapply all migrations
cargo run -p migration -- fresh

# Roll back all applied migrations, then reapply them
cargo run -p migration -- refresh

# Roll back all applied migrations
cargo run -p migration -- reset

# Show the status of all migrations
cargo run -p migration -- status
```

The CLI reads `DATABASE_URL` from the environment (it does not load `.env`):

```sh
DATABASE_URL=sqlite:///path/to/addons.db cargo run -p migration -- up
```
