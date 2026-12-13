# Выборочная сборка Desktop

Android собирается [отдельно с помощью Gradle и NDK](https://github.com/Proteus-harness/Proteus-android#readme).
Для сборки Linux Desktop и portable Android SDK не нужен. Локальные тесты
`proteus-remote` используют синтетический чат, прямые соединения на loopback и
временное хранилище ключей. Запустите из корня Desktop
`python3 scripts/test.py -p proteus-remote --lib`. Тесты проверяют однократное
приглашение, автоматическое сохранение до подтверждения, повторное подключение
двух телефонов после перезапуска, отказ записи, отзыв одного устройства и
отключение доступа для всей группы. Сохранённые привязки разделены по проекту
и профилю локального Core. Клиент с `--origin` не может подтвердить владельца
сервера и не открывает доступ для телефона.

Для проверки публичного ретранслятора запустите из корня Desktop команду
`python3 scripts/test.py -p proteus-remote --lib -- tests::public_relay_without_direct_transport --ignored --exact`.
Сетевой тест не читает профиль пользователя.

Правка интерфейса собирает только Desktop. Core, backend-модули и стандартные
расширения берутся из готовой portable-папки целиком. Отсутствие готового
компонента означает ошибку с подсказкой; скрипты не расширяют сборку автоматически.
Компиляция `proteus-contracts` как зависимости клиента не является сборкой
исполняемого сервера `proteus-core`.

## Выбор компонентов

Команды выполняются из Proteus-desktop. Для локальной сборки используйте
[Forge](#сборка-с-forge): при запуске через `with-forge` таблица команд ниже
работает с `build/Proteus-Forge`. Без `with-forge` команды собирают обычную
поставку `build/Proteus`, как в релизном CI. По умолчанию база совпадает с
папкой результата; `--base /absolute/ready/Proteus` выбирает другую **полную
готовую поставку**.

| Изменение | Команда |
|---|---|
| Интерфейс Desktop, отладочная сборка | `python3 scripts/portable.py --debug --no-archive` |
| Интерфейс Desktop, сборка для замеров | `python3 scripts/portable.py --no-archive` |
| Desktop и процессный протокол расширений | `python3 scripts/portable.py --components desktop extensions --no-archive` |
| Набор расширений | `python3 scripts/portable.py --components extensions --no-archive` |
| Сервер Core и терминальный клиент | `python3 scripts/portable.py --components core --no-archive` |
| Backend-модули | `python3 scripts/portable.py --components modules --no-archive` |
| Явный bootstrap всего стека | `python3 scripts/portable.py --full --no-archive` |
| Копирование готовой поставки без сборки | `python3 scripts/portable.py --reuse-binaries --base /absolute/ready/Proteus --no-archive` |

`--components` принимает любое нужное сочетание `desktop core modules extensions`.
Он несовместим с `--full` и `--reuse-binaries`. Обычный запуск без `--no-archive`
дополнительно создаёт tar.gz. Профиль по умолчанию — обычный `release`;
`--fast` и `--reuse-hosts` удалены. `--debug` предназначен для отладки, а
измерения плавности и памяти выполняются на release. При отладке `portable.py --debug --no-archive`
может использовать dev-артефакты `run.py` из того же checkout, если совпадают профиль,
toolchain, настройки Cargo и каталог сборки. Команда всё равно обновляет Desktop
в выбранной поставке, не меняя Core, модули и расширения: `--no-archive` пропускает
только создание tar.gz. Расширения упаковщик
собирает в release и при выборе `--debug` для остальных компонентов.

Для воспроизводимой поставки используйте `portable.py --full --pinned`.
Режим берёт Core, TUI, Modules и Extensions по закреплённым ревизиям из
`repositories.json` и сверяет ревизии готовой папки перед установкой.
Обычная сборка разработки может брать исходники из соседних checkout или из
`PROTEUS_HARNESS_SOURCE`, `PROTEUS_TUI_SOURCE`, `PROTEUS_MODULES_SOURCE` и `PROTEUS_EXTENSIONS_SOURCE`.

Перед выполнением можно посмотреть выбор без Cargo, клонирования исходников
и изменения готовой поставки:

```sh
python3 scripts/portable.py --plan
python3 scripts/portable.py --components desktop extensions --base /absolute/ready/Proteus --plan
```

`--plan` показывает только намерение, не подтверждает полноту базы или
совместимость протоколов. Реальная выборочная сборка сначала проверяет базу.
Если протокол выбранного Desktop не совпадает с готовыми расширениями,
выберите `--components desktop extensions` явно. Скрипт сам их не пересобирает.

Обновления через `portable.py` одной поставки выполняются последовательно:
в Linux общий advisory lock берётся перед чтением базы и удерживается до
завершения публикации и архивации. Второе частичное обновление с default base читает уже
обновлённую поставку, а не возвращает невыбранные компоненты к старой версии.
Файл `build/.Proteus-Forge.update.lock` (для обычной сборки — `build/.Proteus.update.lock`) сохраняется после завершения; не удаляйте его
во время обновлений. `--plan` по-прежнему не берёт lock и ничего не создаёт.

Это координация участвующих `portable.py`, а не контроль других writers или
изменения внешнего `--base`. Явный `--base` остаётся выбранным snapshot, не merge
текущего destination. Ошибка архивации после успешной публикации не откатывает
уже опубликованный bundle. Архив собирается во временной папке рядом с конечным
файлом и заменяет прежний только после успешного закрытия gzip. Ошибка упаковки
сохраняет прежний архив; права существующего файла сохраняются, у нового
применяется обычная umask. Это не добавляет гарантию сохранности при потере питания.

## Сборка с Forge

Для основной локальной сборки Rust-компонентов на Linux x86-64
используйте Forge 0.1.4 и Rust 1.100.1. Установка тулчейна описана в
[README Core](https://github.com/Proteus-harness/Proteus-core#локальная-сборка-с-forge).

При соседних checkout выполните из `Proteus-desktop` следующую команду.

```sh
repo=$(cd .. && pwd)
PROTEUS_HARNESS_SOURCE="$repo/Proteus-core" \
PROTEUS_TUI_SOURCE="$repo/Proteus-tui" \
PROTEUS_MODULES_SOURCE="$repo/Proteus-modules" \
PROTEUS_EXTENSIONS_SOURCE="$repo/Proteus-desktop-extensions" \
FORGE_HOME=/absolute/path/to/forge-0.1.4 \
  "$repo/Proteus-core/scripts/with-forge" python3 scripts/portable.py \
  --full --no-archive
```

При следующих обновлениях запускайте `portable.py` через `with-forge`, заменив
`--full` флагами нужных компонентов. `--forge` можно указать явно, в том числе
для просмотра `--plan` без обёртки. Для первой частичной сборки из обычной
готовой поставки передайте `--base build/Proteus`.
Ярлык из меню переключается командой `./build/Proteus-Forge/install-shortcut`.
Для Desktop упаковщик использует `CARGO_TARGET_DIR`, заданный `with-forge`,
а артефакты Core и TUI хранит в его подкаталогах `core` и `tui`. Хранилище скомпилированных
крейтов Forge остаётся общим.
Forge 0.1.3 останавливается при сборке SIMD-кода зависимости Desktop `pulp`.
В `share/release-sources.json` полная сборка записывает версии в
`build_environment`, частичная — для выбранных компонентов в
`component_build_environment`. Архивы этого режима имеют имя `Proteus-Forge-*.tar.gz`.

## Терминальный клиент

`--full` и `--components core` устанавливают `bin/proteus` и `bin/proteus-tui` вместе.
В интерактивном терминале запускайте `./build/Proteus/bin/proteus tui`.
Для сборки с Forge используйте `./build/Proteus-Forge/bin/proteus tui`.
Справка доступна через `proteus tui --help`. Переменная `PROTEUS_TUI_CLIENT`
позволяет указать другой клиент при запуске и на состав поставки не влияет.

Исходники нативного Rust-клиента OpenCode находятся в
[`Proteus-tui/packages/cli-rs`](https://github.com/Proteus-harness/Proteus-tui/tree/proteus/packages/cli-rs).
Запуск TUI обходится без Bun и Node.js. Упакованные hook-модули используют Node.js отдельно.
При сборке нужен Linux с родной архитектурой. Кросс-компиляция portable не поддерживается.
Скрипт из закреплённой ревизии TUI скачивает статическую библиотеку OpenTUI, сверяет
SHA-256 архива и заголовок, затем подготавливает библиотеку в `packages/cli-rs/.opentui/`.
Архив остаётся в `build/opentui/` и проверяется при повторном использовании.
На Linux x86-64 с glibc для локального архива подходит, например,
`PROTEUS_OPENTUI_ARCHIVE=/path/to/opentui-native-v0.9.15-linux-x64.zip`.
Переменная `PROTEUS_TUI_TARGET_DIR` задаёт прежний каталог Cargo для клиента, в том числе
с Forge. Для повторного использования должны совпадать профиль и параметры компилятора.

Чтобы повторить сборку Core без сети, заранее подготовьте оба checkout, Rust,
зависимости Cargo, архив OpenTUI и готовую базу. Затем выполните
`CARGO_NET_OFFLINE=true python3 scripts/portable.py --components core --no-archive`.
В этом режиме отсутствие архива в кэше остановит подготовку OpenTUI до загрузки.
`--components desktop` и `--reuse-binaries` сохраняют прежний комплект Core,
включая старые поставки без TUI. Эти команды не загружают исходники или библиотеки TUI.

Ревизия `Proteus-tui` записывается отдельно в `share/release-sources.json`.
Лицензии клиента, звуков и OpenTUI находятся в `share/licenses/Proteus-tui/`.
Проверка перенесённого релизного архива дважды запускает `proteus-tui --version`
и запрашивает `proteus tui --help` с пустым каталогом программ в `PATH`.

## Граница готового компонента

Готовый Core переносится вместе с профилями и терминальным клиентом, модули — со своими исполняемыми
файлами и assets, расширения — целыми пакетами, Desktop — с launcher и значками.
Не смешивайте бинарники из произвольных `target` с assets другого checkout.
`--reuse-binaries` копирует целую базу; изменённые исходники расширений при этом
не упаковываются. Этот режим не подтверждает свежесть исходников.

Частичное обновление модулей сохраняет уже установленный OpenCode runtime,
его launcher и дескриптор.

Выбор всех четырёх компонентов, в том числе через `--components`, создаёт
чистую поставку так же, как `--full`, без копирования базы. Установленные
отдельно Pi/OpenCode Node runtimes в неё автоматически не попадают. Если
профиль их использует, после такой сборки выполните соответствующий
`tool/pi-tools/install.py --prefix /absolute/Proteus` или
`workflow/opencode-runtime/install.py --prefix /absolute/Proteus` из Modules.
Эти installers устанавливают закреплённые npm dependencies; runtime нужно
переносить целиком вместе с его launcher, а не одним изменённым `.mjs`.
Частичное обновление с сохранением базы и `--reuse-binaries` сохраняют эти
дополнительные runtimes.

`share/release-sources.json` сохраняет provenance повторно используемых
компонентов. Выборочная сборка обновляет записи только выбранных исходников,
записывает `build_components` и SHA256 поставляемых бинарников. В частичной
сборке `module_sdk_source` хранит источник упакованного hook SDK отдельно от
бинарника Core. Обновление одного Core сохраняет прежний SDK; пересборка
модулей записывает источник заново. В старой частичной базе поле может отсутствовать.
Подготовка идёт в отдельной папке; прежняя поставка заменяется после успешной сборки и проверки.
Ошибка сборки оставляет рабочую базу на месте.

Перед заменой готовой поставки все упакованные расширения проверяются против
`desktop_protocol` и `desktop_features` итогового `release-sources.json`.
В каждом видимом подкаталоге `share/extensions` должен быть `extension.json`
с идентификатором, совпадающим с именем каталога. Для служебных каталогов
с точкой в начале имени упаковщик проверяет только имеющиеся манифесты.
Проверка действует также для совместной сборки, `--full` и `--reuse-binaries`;
несовместимый результат не заменяет прежнюю поставку. Отсутствующую metadata
Desktop нужно восстановить его явной пересборкой. Структурно полную старую базу
можно исправить совместным обновлением Desktop и расширений: совместимость
проверяется после сборки. На том же этапе упакованный Core создаёт временную
сессию, открывает её повторно и меняет настройку разрешений с каждым
поставляемым хранилищем. Проверка использует синтетический профиль и каталоги
во временной папке. При несовместимости обновите Core и модули вместе.

Разрешение исходников выполняется только для выбранных компонентов:
`PROTEUS_HARNESS_SOURCE`, `PROTEUS_TUI_SOURCE`, `PROTEUS_MODULES_SOURCE`, `PROTEUS_EXTENSIONS_SOURCE`,
соседние checkout или закреплённые revisions из `repositories.json` в
`build/sources`. При выборе модулей дополнительно читаются исходники Core для
hook SDK; сервер Core это не собирает. Для обычной правки UI не нужны pull всех
репозиториев, сборка Core или полный межрепозиторный gate.

## Отдельные символы релиза

Для упаковки Linux-релиза нужны `objcopy` и `readelf` из GNU binutils.
`portable.py` сохраняет символы при сборке Cargo и выносит их из новых
исполняемых ELF-файлов выбранных компонентов. Копии для запуска попадают
в `build/Proteus`, файлы символов — в `build/debug/.build-id/` по GNU build ID.
Режим `--debug` использует обычную упаковку отладочной сборки.
`--reuse-binaries` и перенос невыбранных компонентов копируют готовые
исполняемые файлы байт в байт.

Для диагностики используйте `build/debug` или каталог с `.build-id` из архива
`Proteus-<version>-linux-<arch>-debug.tar.gz` той же поставки. Укажите этот
каталог в GDB перед загрузкой исполняемого файла.

```gdb
set debug-file-directory /absolute/path/to/debug-root
file /absolute/path/to/Proteus/bin/proteus-native
```

## Запуск и проверки

```sh
python3 scripts/run.py /path/to/workspace --config PROFILE
python3 scripts/run.py --base /absolute/ready/Proteus /path/to/workspace
python3 scripts/run.py --build-extensions /path/to/workspace
```

`run.py` собирает dev-клиент через Cargo и использует готовый backend, модули и
расширения из `build/Proteus-Forge`. Для компиляции через Forge запускайте его
через `with-forge`; `--base build/Proteus` выбирает обычную готовую поставку.
`PROTEUS_BIN` и `PROTEUS_EXTENSIONS_DIR` могут задать готовые
компоненты явно. Для backend из базы проверяются её модули. Для внешнего
`PROTEUS_BIN` проверяется собственный `share/modules`, если он есть; без него
runner проверяет только исполняемый файл backend, а не готовность его модулей.
`bin` базы по-прежнему добавляется в `PATH`. Только `--build-extensions`
запускает упаковщик расширений.
При восстановлении Desktop передаёт собственному HTTP-процессу каталог одной
из необходимых вкладок как подсказку `PROTEUS_HTTP_PREFERRED_SESSION`.
Старый Core без этой оптимизации запускается как прежде. Подсказка при
подключении через `--origin` не передаётся. Для этого подключения и запуска
с `--agent codex` локальный Core и его модули не требуются.
При повторе `--agent` применяется последнее значение. Аргументы после `--`
передаются приложению в исходном порядке.

Терминальный движок Ghostty собирается как нативная библиотека. Если он выбран
Cargo features (включая default), `portable.py`, `run.py` и полный `test.py`
автоматически готовят закреплённый Zig 0.17.0 и его build-зависимости в
`build/tools`. Это однократные загрузки с проверкой SHA256 Zig и content hashes
пакетов; последующие сборки используют кэш. В portable эти инструменты не
попадают. Свой Zig той же версии можно задать через `ZIG=/absolute/path/to/zig`;
скрипты сохраняют этот выбор и настройки Cargo target/cache.

`--plan`, `--reuse-binaries`, сборка только Core/модулей/расширений и обычные
headless-проверки diff/tabs/codex-client/terminal не готовят Ghostty toolchain.
Cargo `--no-default-features` также пропускает подготовку, пока Ghostty не
включён явно. Для прямого вызова Cargo с Ghostty сначала выполните
`python3 scripts/terminal_toolchain.py`; она напечатает абсолютный `ZIG`, который
нужно передать Cargo. При уже подготовленных Zig dependencies достаточно своего
`ZIG` нужной версии. Это относится и к прямой headless-проверке
`cargo test -p proteus-terminal --features ghostty-vt`.

```sh
python3 scripts/test.py                    # только Desktop workspace
python3 scripts/test.py -p proteus-diff --lib
python3 scripts/test.py -p proteus-tabs --lib
python3 scripts/test.py --extensions       # wire-проверка готового набора
python3 scripts/test.py --build-extensions # явная сборка набора и wire-проверка
python3 -m unittest discover -s scripts -p 'test_release*.py'
(cd scripts && python3 -m unittest test_portable_serialization)
```

Обычный `test.py` не готовит расширения и не включает их межрепозиторную
проверку. `--extensions` проверяет готовые бинарники в `packages/<id>/bin`
разрешённого checkout расширений; это не выбор portable через `--base`.
`--build-extensions` сначала готовит эти бинарники. Флаги runner действуют
до разделителя `--`, после него находятся аргументы libtest.

Проверка трёх WGSL-вариантов рендерера входит в unit-тесты клиента:
отдельного integration target для неё нет. Поэтому она не требует второй
сборки обычного GUI-бинарника рядом с тестовым executable. Для проверки
только этой границы используйте фильтр `renderer_tests`; для тем —
`ui::theme`. Проверки цветов читают текущие JSON и проверяют их разрешение
схемой, контраст и состояния, без второй ручной таблицы тех же цветов.

Проверки vendored-крейтов запускаются отдельно через `scripts/test_vendor.py`.
Его проекция сохраняет ссылки на исходные build-script inputs, приватный
Cargo.lock и dev/test-профили клиента. Неизменённые файлы проекции не
перезаписываются, поэтому повторная команда может использовать готовые
артефакты; различающиеся Cargo features всё равно создают отдельные варианты.
Запускайте релевантный фильтр вместо полного upstream-набора для локальной
правки. Известные ограничения полного набора остаются в `PROTEUS-PATCHES.md`
соответствующего vendor-крейта.

Для правки документации проверьте содержание, ссылки и `git diff --check`.
Для сборочного скрипта запустите тест изменённой операции. Если изменились
состав поставки, установка ярлыка или запуск приложения, проверьте этот
сценарий на собранном пакете. При изменении поведения интерфейса выполните
затронутые Rust-тесты и проверьте взаимодействие в нативном окне.

Для проверки правки штатного виджета в сборке из ярлыка пересоберите
`--components extensions`. Стороннее расширение с собственным ID можно
собрать командой `python3 package.py --package <id>` и установить ZIP через
менеджер расширений.
Один backend-модуль обновляется его собственной командой
`python3 package.py --package <id> --install /absolute/ready/Proteus`.
Изменение общего SDK/контракта требует проверки затронутых потребителей.

Полный релизный CI выбирает сборку явно через `portable.py --full`;
Desktop release gate явно использует `test.py --build-extensions`.
Локальная команда по умолчанию не становится полным релизом из-за правил CI.

### Обновление модуля во время работы

Для проверки каталога укажите папку распакованной поставки с
`proteus` и `proteus-session-storage-module`. Нужны Git, Python 3 и
сборка хранилища с Conversation.

```sh
PROTEUS_TEST_CATALOG_BIN_DIR=/absolute/path/to/Proteus/bin \
  python3 scripts/test.py -p proteus-native --bin proteus-native \
  live_catalog_update_keeps_active_workers -- --ignored --test-threads=1
```

Тест запускает окно настроек в тестовом окружении GPUI без дисплея и
подключается к локальному HTTP-агенту из указанной папки. Он создаёт
изолированный профиль и локальный Git-каталог, собирает ZIP и устанавливает
две версии одного модуля. Пока в каждой версии выполняется отдельный ход,
агент отклоняет несовместимое обновление. Тест сверяет профиль и квитанцию,
затем возвращает первую версию через повторную публикацию в том же каталоге.
Новый чат получает её ответ до завершения обоих прежних ходов. После
перезапуска агента проверяются оба сохранённых ответа и выбранная версия.
Проверка использует код Desktop из текущего дерева и серверные бинарники
из поставки. Нативное окно поставляемого Desktop в этом тесте не запускается.

### Проверка хранилища чата

Передайте новую поставку и предыдущую сборку, которая поддерживает явный
выбор JSONL и SQLite. Нужны Python 3.11 или новее и Node.js.

```sh
python3 scripts/test_storage_upgrade.py \
  --current /path/to/new/Proteus --previous /path/to/previous/Proteus
```

Стенд создаёт физические журналы старой сборкой. Проверяет, что новый агент
пропускает их в списке, отклоняет прямое открытие и оставляет записи без
изменений. Отдельно проверяются новая Conversation, два PNG, восстановление
после потери кэша и вызов инструмента после перезапуска.

Для проверки самостоятельных операций и отчётов между двумя версиями
с поддержкой отчётов выполните

```sh
python3 scripts/test_operations_upgrade.py \
  --current /path/to/new/Proteus --previous /path/to/previous/Proteus \
  --require-previous-reports
```

Проверка меняет вычислитель во время запроса и сверяет сохранённые результаты
после перезапуска и отката. Для старого пакета без поддержки отчётов уберите
`--require-previous-reports`.

## Корпуса и измерения

Используйте готовые синтетические чаты или готовый seeder. Не компилируйте
Core ради UI-fixture. Целевая сборка генератора нужна при изменении его кода
или формата истории и необходимости нового корпуса, либо по явному поручению
получить новую fixture таким способом. Постоянные тесты и стенды хранятся в
проекте, а не создаются заново в `/tmp`.

«Внешний вид → Интерфейс → FPS-метр» показывает в заголовке окна частоту
перерисовки и пиковое время `Window::draw` за последний замер. Значения
обновляются на запрошенных приложением кадрах и сохраняются в покое.

Для нативного окна задайте `PROTEUS_FRAME_STATS=1`. Пока окно рисует
кадры, stderr примерно раз в секунду показывает p50 и p95 времени
`Window::draw`, время стадий `LayoutStats`, количество построенных и
переиспользованных представлений, активность слоёв прокрутки и общий
счётчик уведомлений от Core. `list_layer_raster_submissions` считает
слои списков, добавившие тайлы при построении сцены. `list_layer_row_replays`
считает слои, добавившие примитивы сохранённых строк. Общий
`layer_frames_composited` не различает эти режимы.
Это не отправки на GPU, попадания в его кэш или показ кадров на дисплее.

[Native history](examples/performance/native-history/README.md) сравнивает
запуск, повторный запуск, RSS/PSS и CPU настоящего приложения на 5 000/50 000
сообщений с готовыми runtime-компонентами.
[Build cost](examples/performance/build-cost/README.md) измеряет время,
CPU, память дерева сборки, размер поставки и граф зависимостей только выбранных
компонентов:

```sh
python3 examples/performance/build-cost/run.py --output "$PWD/build/performance/build-ui" --jobs 2 --runs 2
python3 examples/performance/build-cost/run.py --output "$PWD/build/performance/build-ui-extensions" --components desktop extensions --jobs 2 --runs 2
```

Git-штамп Desktop отслеживает HEAD и текущую ссылку, в том числе после
`git pack-refs` и в linked worktree. Если loose ref отсутствует, build script
наблюдает существующий ближайший каталог внутри `refs` и существующее
хранилище ссылок, а не отсутствующий файл. Изменение соседней ссылки в этом
каталоге или общего `packed-refs` может консервативно вызвать пересборку;
неизменный checkout не должен пересобираться лишь из-за packed ref.
Штамп остаётся short HEAD: отдельные tags и dirty-файлы не добавляют version
или dirty suffix. Механизм штампа не меняет профиль и выбор компонентов.

Обычный release сохраняет `opt-level=3` и ThinLTO. Только часто
изменяемый пакет `proteus-native` использует 16 codegen units и incremental;
профили зависимостей сохраняются. Это ускоряет повторную генерацию кода,
но требует дополнительного кэша в `target/release/incremental` и может
увеличивать бинарник. Не удаляйте этот кэш между локальными правками.
Первый запуск нового профиля и повтор после изменения исходников — разные
измерения; повтор без изменений проверяет только freshness Cargo.

Контрольный замер на Linux, два Cargo jobs и готовые зависимости: одинаковое
изменение строки версии заняло 355,84 с на прежнем профиле и 229,58 с после
заполнения нового кэша. Первое заполнение — 276,54 с, повтор без изменений —
0,52 с. Бинарник вырос с 77,12 до 88,98 МиБ. Это замер небольшой правки
native-крейта, не обещание такого же ускорения чистой сборки всего стека.
Правила Cargo для [codegen units и incremental](https://doc.rust-lang.org/cargo/reference/profiles.html#codegen-units).

Регрессии этой границы — `scripts/test_release_build_commit.py`: маленький
offline Cargo fixture без GPUI/Core проверяет повторную release-сборку,
переходы loose/packed, nested branch, detached HEAD и linked worktree.
Это проверка freshness и штампа, не замер скорости приложения.

Сохраняйте `target` и кэши. Указывайте компоненты, состояние кэша и фактические
метрики; повторная сборка с существующим кэшем не называется холодной. Не
запускайте runtime-бенчмарки одновременно со сборкой: нагрузка искажает время.
