# Autonomous Server And Web Client Debug

## When to use

Use this when the user needs a local isolated 1C debug contour for HTTP
services, web services, web-client checks, client MCP automation, or runtime
artifact analysis.

Do not use this for production deployment. Do not introduce a separate web
server deployment skill surface; runtime setup must stay behind MCP `unica`.

## Primary path

Runtime идёт через `unica.run`: вызов без `op` отдаёт словарь операций и
контракт каждой — `argsSchema`, `execution`, `previewRequired`,
`dryRunRequired`. Контракт вызова бери оттуда, а не из этого текста;
используй опубликованную `argsSchema`; при `support.state: limited`
разрешено только подмножество `support.supportedArgs`. Недоступной операции
в словаре нет. Для плановой операции сначала проверь результат
`dryRun: true`, затем исполняй запрос с `dryRun: false`. Preview
не фиксирует входы между вызовами. Не обходи контракт прямым runner-ом.

## Existing file infobase

Check the installed dictionary for `standalone.status`, `standalone.start`,
`standalone.restart` and `standalone.stop`. Missing operations require a
compatible Unica package. Ask before changing the local project profile.
If `v8project.local.yaml` contains `infobases.origin.connection: File=.local/ib`,
replace that connection with the following mapping. Keep the existing directory,
credentials and unrelated settings. Do not mix the managed target with an
external gate, a DBMS section or a connection inherited from another layer.

```yaml
infobases:
  origin:
    standalone:
      managed:
        name: demo
        db-path: .local/ib
```

On macOS use an ordinary user and install the server components of 1C.
The managed server runs with scheduled jobs disabled. The web client, SSH
and monitor bind to loopback. The direct gateway can listen on all interfaces.
Use a trusted network and protect access to the infobase.

1. Call `unica.run` with `{"op":"standalone.status"}`. Inspect ownership.
   If a different project owns the process, leave it running.
2. For a stopped base preview `{"op":"standalone.start","dryRun":true,"args":{"debug":false}}`.
   Check the plan, then set `dryRun` to `false`. A missing `debug` option preserves
   the previous mode. Use `standalone.restart` to change it on a running server.
3. Follow a returned Task with `unica.task.result` using its original `taskId`,
   including after reconnecting. Use the resulting `data.url` exactly as returned
   when `data.httpReady` is true. Open it in the requested browser and verify
   the application and its data. A preview never supplies a verified URL.
4. After restart, check the new PID and use the fresh URL. Preview and execute
   `standalone.stop` for your own server. Confirm `not_running` with status.

For HTTP failures, see [runtime diagnostics](../platform/runtime-diagnostics.md).
Use `log-analysis` for event logs and technological logs.

## Related references

- `../tooling/v8project.md`
- `../tooling/runtime-build.md`
- `../specs/web-spec.md`
