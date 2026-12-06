# Start Stowpot with Docker Compose

Install Docker with Compose. The runtime and scanner images are available for Linux AMD64 and ARM64. On macOS or Windows, use Docker Desktop with Linux containers.

1. Copy `.env.example` to `.env` and set `STOWPOT_POSTGRES_PASSWORD` to a generated password. Keep the two image references from the template. Change `STOWPOT_PORT` if port 8080 is already in use.
2. Start the stack and bootstrap the administrator.

   ```sh
   docker compose --profile workers pull
   docker compose --profile workers up -d --no-build --wait --wait-timeout 300
   docker compose run --rm --no-deps stowpot bootstrap Home
   ```

3. Save the returned administrator token securely. Stowpot serves REST at `http://127.0.0.1:8080/v1/` and Streamable HTTP MCP at `http://127.0.0.1:8080/mcp`. Use the configured port if you changed it. Send the token as a bearer credential and issue a separate scoped credential for integrations.

To import a folder, mount it read-only in a temporary container and keep its session file between runs. Use a distinct session path for each folder. On macOS and Linux, set `IMPORT_DIR` to the absolute folder path and `STOWPOT_TOKEN` to a write credential before running this command.

```sh
docker compose run --rm --no-deps -T --volume "$IMPORT_DIR:/import:ro" \
  -e STOWPOT_TOKEN import /import --session /var/lib/stowpot/assets/.home-import
```

In PowerShell, set `$env:IMPORT_DIR` to an absolute path Docker Desktop can mount and set `$env:STOWPOT_TOKEN` to a write credential.

```powershell
docker compose run --rm --no-deps -T --volume "${env:IMPORT_DIR}:/import:ro" -e STOWPOT_TOKEN import /import --session /var/lib/stowpot/assets/.home-import
```

The API binds to loopback by default. PostgreSQL and ClamAV stay on the private Compose network. Use the same Compose project and volumes when restarting or upgrading. See the [deployment guide](docs/deployment.md) for HTTPS, encrypted backups and recovery.

See the [OpenAPI contract](docs/openapi.yaml) and [MCP tool reference](docs/mcp-tools.md) for client integration.

The corresponding source and license for this bundle are included in `stowpot-source.tar.gz` and `LICENSE`.
