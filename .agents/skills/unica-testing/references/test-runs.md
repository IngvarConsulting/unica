# Что запускать

Начни с точного теста, затем проверь затронутое поведение и необходимые ворота.
Расширяй или повторяй запуск после изменений, сбоя, новой неопределённости
или требования CI. Успешный достаточный прогон не требует повторного большого
запуска ради уверенности. Исследования платформы за feature `research`
и команды `scripts/research/` выбирай только для соответствующей задачи.

`scripts/ci/run-tests.py` выбирает наборы целиком. `--profile pr` допускает
`small`, `queue`/`main` — `small` и `medium`, `release`/`all`/`large` — все размеры.
`--ecosystem rust|python|all` сужает экосистему; `--suite tests/ci|tests/dev`
и `--only-size` относятся только к Python. `--dry-run` лишь печатает команды.
Ночной профиль ворот `large` выбирает nextest `nightly-full`, полный Rust-набор
и оба Python suites, на Windows тоже — без исключений по платформе.
Nextest-профиль `large` остаётся каталогом
тяжёлых тестов для классификатора размеров; это другое назначение.

В CI `--phase build` создаёт архивы и полные планы всех полос раннера
(`--prepared` — каталог архивов джобы, `--results` — каталог отчёта);
`--phase run` исполняет их в той же джобе без Cargo-компиляции. Состав полос
по профилю и ОС задаёт `ci_rust_lanes.lanes`. `--phase verify` сверяет
объединение результатов с полным планом по ревизии, ОС, конфигурации
и попытке workflow. Для локальной точечной проверки сохраняй обычный
nextest-вызов. Исключение — тесты на подготовленный бинарь `unica`
из ordinary-архива (возможность `archive-fixture-binary`): вне
`run-tests.py --rust-lane ordinary` (фазы `run` и `medium` по архиву
из `build`) они пропускаются с этой причиной. Раскладку джоб, подготовленный ordinary binary для Python
и теневой selector описывает справка
в [конвейере](ci-pipeline.md).

Перед ревью запусти `python scripts/ci/acceptance_corpus.py --check` и
`python -m unittest tests.ci.test_acceptance_controls.JourneyReviewTests`
для изменений корпуса. Эти проверки сверяют форму цепочек и манифесты.
Для результата клиента проверь сценарий на собранной Unica текущей ревизии.
Полный профиль `source` запускается командой

```sh
python -m unittest tests.ci.test_acceptance_scenarios.AcceptanceCorpusRunTests.test_every_wire_answers_its_frozen_classes
```

Сверь профиль и ID с фактически выполненными проверками.
В CI не запускай Codex или интерфейс Дизайнера. Перед выпуском вручную проверь затронутую задачу
[в Codex](../../../../CONTRIBUTING.md#приёмка-агентом-codex) или
[в редакторе](../../../../tests/fixtures/acceptance/designer/).
Протоколы Codex и вердикт по их хешу оставь в `.session-temp/acceptance-agent/`.
При недоступности клиента укажи, что ручная проверка не выполнена.

CI выбирает профиль по событию: pull request исполняет `pr`, очередь слияния
в `main` — `queue` (оба в `.github/workflows/ci.yml`), тег — `release`, кнопка и ночь —
свой (`main` или `large`) в `.github/workflows/release.yml`. Поэтому `medium` впервые
исполняется в очереди. Зелёный PR не доказывает зелёную очередь. Тесты macOS и Windows
идут только в полном прогоне: ночью, на теге и по кнопке. Границы отбора и независимость
линта от тестов описаны в [конвейере](ci-pipeline.md).
Порядок ворот описан в [разделе CONTRIBUTING](../../../../CONTRIBUTING.md#ворота-pull-request).

Перед снятием черновика выбери тесты изменённого поведения и его
потребителей. Для текстовой правки вычитай diff и проверь затронутые
ссылки и команды. Состав полного серверного прогона указан выше.

Перед push запусти `medium`-проверки, которые исполняют изменённое поведение.
В Rust это тесты затронутого модуля и цели `crates/<crate>/tests/`; запускай
их с профилем `queue`, он повторяет отбор очереди. Например, правку демона,
каталога инструментов или словаря `run` проверяет фильтр
`-E 'test(/^infrastructure::daemon::server::/)'`: профиль `pr` исключает весь
этот модуль. Правку словаря `can` проверяет
`-E 'test(/^infrastructure::daemon::v13_can_honesty_tests::/)'`: его
длительные проверки идут только с очереди. В Python найди объявления `MEDIUM` в модулях
`tests/ci` и `tests/dev` и выбери их по предмету правки: например,
изменённое описание в `tool_catalog.rs` проверяет
`tests.ci.test_tool_surface_ledger`.

Тест читает файлы своего крейта. Файл вне него объявляется в
`[package.metadata.unica] inputs` его `Cargo.toml`. Страж
`scripts/ci/check-crate-read-boundary.py` отказывает, если необъявленных чтений
больше `read-outside-baseline`; `--report` показывает их по крейтам,
`--write-baseline` снижает порог после переноса.

Рабочий код не пишет версии формата и платформы литералами: он спрашивает
профиль или семейство форматов. Страж `scripts/ci/check-version-literals.py`
считает такие литералы в рабочем коде каждого крейта и отказывает, если их
больше `version-literal-baseline` в `[package.metadata.unica]`; `--report`
показывает места, `--write-baseline` снижает порог после правки.

Правку Rust может остановить Python-страж: например, храповик отказов считает
места по всему дереву, и поиск по имени изменённого файла его не находит.
Перед push запусти малую полосу `tests/ci`, которую исполняют ворота PR:
`python3.12 scripts/ci/run-tests.py --profile pr --ecosystem python --suite tests/ci`.

На Windows до PR запускай применимые модули тестов и стражи. Полную полосу исполняет CI на Linux.

Наборы Python устойчивы к нагрузке CPU и могут идти параллельно со сборкой,
clippy и тестами Rust. Тест, чей исход зависит от скорости машины, — дефект.
Готовность жди по событию, а не сном; бюджет старта процесса и наблюдения
отделяй от проверяемого срока; где тест завершается событием, срок только
предохраняет от зависания. Проверяемый срок сохраняй, а фейк в таком тесте
заведомо не отвечает. Границу длительности выражай через контракт, например
«меньше времени жизни держателя», а не через запас на скорость раннера.

Для точечной проверки используй nextest или unittest напрямую. Например:

```sh
cargo nextest run -p unica-coder --lib --profile default -E 'test(/^infrastructure::workspace::medium_tests::git_worktree_boundary_prevents_parent_workspace_discovery$/)'
python3.12 -m unittest tests.ci.test_rust_platform_boundary.RustPlatformBoundaryTests.test_repository_currently_complies_with_platform_boundary
```

Подставляй фактический crate, target и полное имя теста. `default` избегает
исключения нужного `medium`-теста фильтром `pr`. Python требует 3.12 и
зависимостей из `tests/ci/requirements.txt`. Для отчёта набора используй
`--results <каталог>`; подробности — в
[CONTRIBUTING.md](../../../../CONTRIBUTING.md#отчёт-allure-локально).

`all` не означает все features и ignored-тесты. Для условной цели проверь
`required-features` в Cargo.toml. Штатный runner отдельно запускает
`daemon_receipt_ledger` с `receipt-ledger-test-support`, когда профиль допускает
`medium` или `large`. При точечном запуске этой цели нужны
`-p unica-product --features receipt-ledger-test-support --test daemon_receipt_ledger`;
не включай эту feature всему workspace: она меняет путь fail-stop.
Ignored-тест запускай осознанно через `--run-ignored only` с точным фильтром
и выполненными предусловиями из причины пропуска.

Убедись по выводу, что нужный тест действительно исполнился. Ноль тестов,
skip, list и dry-run не доказывают поведение. При неясном отборе проверь
`cargo nextest list` с теми же target, features, профилем и фильтром; команда
может компилировать. У nextest настроен повтор: зелёный итог после падения
первой попытки не закрывает вопрос нестабильности.
