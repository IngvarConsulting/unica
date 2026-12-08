---
id: CTR.WIRE.CANONICAL-TOOL-PROFILES
---

# Версия протокола MCP и объявление Tasks определяют каталог инструментов

Основные инструменты Unica включают `unica.view`, `unica.apply`, `unica.resolve`,
`unica.search`, `unica.check`, `unica.diff`, `unica.run`, `unica.docs`
и `unica.dependencies.install`.

Для `2026-07-28` состав каталога определяет объявление Tasks в конкретном
запросе `tools/list`. С Tasks каталог содержит основные инструменты.
Без Tasks к ним добавляются `unica.task.get`, `unica.task.result` и
`unica.task.cancel`. Прежние версии протокола также получают эти три инструмента.

`tools/call` определяет способ выдачи результата по своим возможностям.
Если вызов использует другой набор возможностей, клиент может запросить
соответствующий каталог. Продолжение доступно в профиле выдавшего его вызова.
