# Сборка Desktop на Linux

Команды выполняются из корня `Proteus-desktop`. Для разработки на Linux x86_64
используйте [Forge](#сборка-с-forge). Для сборки только из этого репозитория
с закреплёнными зависимостями подходит обычный Cargo.

Нужны Git, Python 3.11+, [Rust из rust-toolchain.toml](rust-toolchain.toml),
компилятор C/C++, pkg-config и библиотеки GPUI. Для упаковки JavaScript-хуков
нужен Node.js 22.18+, для символов релиза — GNU binutils. Полный набор пакетов
Ubuntu приведён в [рабочем процессе CI](.github/workflows/release.yml).
На Fedora для линковки установите следующие пакеты.

```sh
sudo dnf install binutils libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel \
  fontconfig-devel freetype-devel
```

Первая обычная сборка берёт Core, TUI, Modules и Extensions из
[repositories.json](repositories.json). Desktop собирается из текущего каталога.

```sh
python3 scripts/portable.py --full --pinned --no-archive
./build/Proteus/proteus-native --choose-workspace
```

### Аллокатор Desktop

На Linux x86_64 с glibc в обычную сборку входит jemalloc. Замена охватывает
Rust и вызовы malloc из C внутри клиента, в том числе дерево разбора кода.
Для сборки нужны также make и компилятор C. В [.cargo/config.toml](.cargo/config.toml)
заданы четыре арены jemalloc и кэш потока для объектов до 8 КиБ. Свободные
страницы возвращаются системе без задержки после разметки и компиляции шейдеров.
Запускайте Cargo из этого каталога, чтобы он прочитал настройки. В дочерние процессы переменная
MALLOC_CONF не передаётся приложением. На других платформах остаётся системный аллокатор.

Для сравнения или работы под инструментами диагностики соберите клиент
с системным аллокатором командой
`cargo build --locked --release --no-default-features --features ghostty-vt`.
Для сборки без Ghostty с jemalloc используйте
`cargo build --locked --release --no-default-features --features jemalloc`.

## Сборка с Forge

Установите [Forge по инструкции Core](https://github.com/Proteus-harness/Proteus-core#локальная-сборка-с-forge).
Для Desktop нужен Forge 0.1.4. При нестандартном пути задайте `FORGE_HOME`.
Если репозитории лежат рядом, обёртка и упаковщик найдут их автоматически.

```sh
../Proteus-core/scripts/with-forge python3 scripts/portable.py --full --no-archive
./build/Proteus-Forge/proteus-native --choose-workspace
```

Для следующих правок интерфейса достаточно обновлять Desktop в той же папке.

```sh
../Proteus-core/scripts/with-forge python3 scripts/portable.py --no-archive
```

В release для клиента и GPUI сохраняется `opt-level = "s"`: более агрессивная
оптимизация размера замедляла прокрутку. Для `naga`, `wgpu-core`, `wgpu-hal`,
`zbus`, `zvariant`, `usvg` и `accesskit_unix` используется `opt-level = "z"`.
При сборке клиента Linux x86_64 GNU
используются упакованные относительные релокации (DT_RELR) и `--icf=safe`.
[Сценарий LLD](scripts/text-layout.ld) располагает рядом функции одной подсистемы,
чтобы при открытии чата Linux загружал меньше соседних страниц с кодом,
например, настроек и декодеров изображений. Это меняет порядок функций,
а не набор возможностей. Для сравнения измеряйте PSS исполняемых страниц
`proteus-native` в `/proc/<pid>/smaps`, а не размер файла на диске.

Минимальная версия glibc для поставки остаётся 2.39. Эти параметры относятся
только к release-сборке `proteus-native`, не к Core, TUI или модулям.

Для первой частичной сборки с Forge можно взять готовую базу через
`--base build/Proteus`. Ярлык переключает `./build/Proteus-Forge/install-shortcut`.
Обёртка задаёт `CARGO_TARGET_DIR`, Core и TUI используют его подкаталоги
`core` и `tui`. Флаг `--forge` позволяет посмотреть план без обёртки.

## Выбор компонентов

Добавьте нужные флаги к `python3 scripts/portable.py`. Через `with-forge`
результат попадёт в `build/Proteus-Forge`, без него — в `build/Proteus`.
По умолчанию эта же папка служит базой частичной сборки.

| Что обновить | Флаги |
|---|---|
| Только Desktop для отладки | `--debug --no-archive` |
| Только Desktop для замеров | `--no-archive` |
| Клиент и протокол расширений | `--components desktop extensions --no-archive` |
| Штатные расширения | `--components extensions --no-archive` |
| Core и терминальный клиент | `--components core --no-archive` |
| Модули агента | `--components modules --no-archive` |
| Core вместе с модулями | `--components core modules --no-archive` |
| Все компоненты с нуля | `--full --no-archive` |
| Скопировать готовый комплект | `--reuse-binaries --base /absolute/ready/Proteus --no-archive` |

`--components`, `--full` и `--reuse-binaries` взаимоисключающие. `--pinned`
требует `--full`. Для локальной разработки приоритет имеют переменные
`PROTEUS_HARNESS_SOURCE`, `PROTEUS_TUI_SOURCE`, `PROTEUS_MODULES_SOURCE`,
`PROTEUS_EXTENSIONS_SOURCE`, затем соседние репозитории, затем закреплённые
ревизии в `build/sources`. Модулям нужен также исходный код Core для SDK хуков.
Сборка `proteus-contracts` в составе клиента не пересобирает сервер.

Чтобы включить локальные изменения Desktop, Core, Modules и Extensions,
из корня Desktop явно задайте пути к соседним деревьям. Опустите `--pinned`,
иначе упаковщик проигнорирует эти пути и возьмёт версии из `repositories.json`.

```sh
export PROTEUS_HARNESS_SOURCE="$PWD/../Proteus-core"
export PROTEUS_MODULES_SOURCE="$PWD/../Proteus-modules"
export PROTEUS_EXTENSIONS_SOURCE="$PWD/../Proteus-desktop-extensions"
../Proteus-core/scripts/with-forge python3 scripts/portable.py --full --no-archive
```

Без Forge последняя команда выглядит как `python3 scripts/portable.py --full --no-archive`.
Проверьте ревизии в `share/release-sources.json` собранной папки.

По умолчанию профиль — release. Расширения собираются в release и при
`--debug`. Без `--no-archive` упаковщик дополнительно создаёт tar.gz.
Для просмотра выбора без компиляции и изменений используйте `--plan`.

```sh
python3 scripts/portable.py --forge --plan
python3 scripts/portable.py --components desktop extensions --base /absolute/ready/Proteus --plan
```

## Граница готового компонента

При запуске Desktop добавляет недостающие подписки штатных хуков в сохранённые
профили и встроенные роли. Настройки лимита кадра и освобождения процесса
при простое сохраняются. Явные подписки и команды пользователя остаются без изменений.
Для неизменённых копий комплектных профилей действует
[одноразовое обновление таймаута модели](docs/distribution.md#таймаут-модели-и-откат).

Упаковщик проверяет базу при реальной сборке. Отсутствующий компонент
останавливает сборку. Из готовой базы копируются целые пакеты, включая
исполняемые файлы, профили, значки и ресурсы. Явный `--base` задаёт источник
всех невыбранных компонентов. `--reuse-binaries` сохраняет и старые бинарники,
даже если соответствующие исходники изменились.

Полная сборка и выбор всех четырёх компонентов создают чистую папку.
Для профилей с дополнительными средами Pi или OpenCode после неё запустите
в репозитории Modules соответствующий установщик с `--prefix /absolute/Proteus` —
`python3 tool/pi-tools/install.py` или `python3 workflow/opencode-runtime/install.py`.
Они устанавливают и зависимости npm. Частичная сборка сохраняет эти среды.

Перед заменой рабочей папки упаковщик проверяет манифесты `share/extensions`
по `desktop_protocol` и `desktop_features`. При несовместимости обновите
Desktop и Extensions вместе. Собранный Core открывает тестовую сессию повторно
и меняет разрешения с каждым поставляемым хранилищем. При несовместимости
этой пары обновите Core и Modules вместе.

В `share/release-sources.json` записаны ревизии, среда сборки и SHA-256
бинарников. Для повторно используемых компонентов сохраняются прежние данные.
`module_sdk_source` относится к SDK хуков в модулях и меняется при их пересборке.

Параллельные обновления одной папки через `portable.py` идут по очереди.
Не удаляйте файлы `build/.Proteus*.update.lock` во время сборки. Блокировка
не защищает от изменения внешней базы другими программами. Ошибка сборки
оставляет рабочую папку на месте. Архив заменяется отдельно после публикации
папки. При ошибке упаковки сохраняются новая папка и прежний архив.

На Linux обновление не удаляет поставку, пока из неё выполняется нативный
бинарник. Например, запущенный Core может снова запустить `bin/proteus`
своего поколения. Каждое такое поколение остаётся целиком в отдельной папке
`build/.Proteus-Forge.retired-*` (без Forge — `build/.Proteus.retired-*`).
После выхода последнего процесса её уберёт следующая публикация в ту же
папку. Фоновая уборка не запускается.

Упаковщик проверяет занятость исполняемых файлов без записи данных. Если
проверка невозможна, он оставляет поколение. Для автоматической уборки нужна
метка `user.proteus.retired.v1` (поддержка `user.*` xattr). Если сохранить
метку не удалось, новая версия уже может быть на месте, а `.previous` блокирует
следующее обновление. Проверьте обе папки и завершите старые процессы перед
ручным восстановлением. Не удаляйте `.previous` или `.retired-*` у работающей
поставки.

## Терминальный клиент

`--full` и `--components core` устанавливают `bin/proteus` и `bin/proteus-tui`
вместе. В терминале из папки поставки запустите `./bin/proteus tui`.
Справка — `./bin/proteus tui --help`. `PROTEUS_TUI_CLIENT` меняет клиент при
запуске. Для самого [Rust-клиента](https://github.com/Proteus-harness/Proteus-tui/tree/proteus/packages/cli-rs)
Bun и Node.js не требуются. Лицензии лежат в `share/licenses/Proteus-tui/`.

Сборка выполняется на Linux для текущей архитектуры. Скрипт TUI загружает
архив OpenTUI в `build/opentui/` и проверяет SHA-256. Локальный архив задаётся
через `PROTEUS_OPENTUI_ARCHIVE`, каталог Cargo клиента — через `PROTEUS_TUI_TARGET_DIR`.
Для автономной пересборки Core заранее подготовьте исходники Core и TUI,
Rust, зависимости Cargo, архив OpenTUI и готовую базу. Затем используйте
`CARGO_NET_OFFLINE=true python3 scripts/portable.py --components core --no-archive`.
Обновление одного Desktop и `--reuse-binaries` сохраняют прежний набор Core.

## Запуск и проверки

`run.py` собирает клиент для отладки. Готовые Core, модули и расширения
берутся из `build/Proteus-Forge`. Для компиляции через Forge нужна обёртка.
Для обычной сборки укажите базу явно.

```sh
../Proteus-core/scripts/with-forge python3 scripts/run.py /path/to/project --config PROFILE
python3 scripts/run.py --base build/Proteus /path/to/project
python3 scripts/run.py --build-extensions /path/to/project
```

`PROTEUS_BIN` и `PROTEUS_EXTENSIONS_DIR` задают готовые компоненты отдельно.
Для внешнего сервера без `share/modules` скрипт проверяет только бинарник.
При [подключении через --origin](docs/usage.md#профили-и-подключение) локальный
Core не требуется. После `--` аргументы передаются приложению.

`run.py`, `portable.py` и `test.py` готовят закреплённый Zig для Ghostty
в `build/tools` при необходимости. Перед прямым вызовом Cargo с `ghostty-vt`
(включён по умолчанию) запустите `python3 scripts/terminal_toolchain.py`
и задайте переменной `ZIG` напечатанный абсолютный путь. Для подробной
отладки есть `CARGO_PROFILE_DEV_DEBUG=2` и `CARGO_PROFILE_TEST_DEBUG=2`.

```sh
python3 scripts/test.py
python3 scripts/test.py -p proteus-diff --lib
python3 scripts/test.py -p proteus-tabs --lib
python3 scripts/test.py -p proteus-remote --lib
python3 scripts/test.py --extensions
python3 scripts/test.py --build-extensions
python3 -m unittest discover -s scripts -p 'test_release*.py'
(cd scripts && python3 -m unittest test_portable_serialization test_package_publication)
python3 scripts/check_licenses.py
```

Без флагов `test.py` проверяет рабочую область Desktop. `--extensions`
использует готовые `packages/<id>/bin` из репозитория расширений.
`--build-extensions` сначала собирает их. Для шейдеров и тем подходят фильтры
`renderer_tests` и `ui::theme`. Проверки кода в `vendor/` запускает
`scripts/test_vendor.py`. Ограничения указаны в `PROTEUS-PATCHES.md` каждого крейта.

В Desktop используется GPUI Fast 0.1.24 с локальными правками. Виджеты
`gpui-kit`, `gpui-base`, `gpui-component` и каталог `gpui-kit-assets`
закреплены на 1.1.0. Поддержку X11 включает флаг `x11` в Kit, Wayland —
платформенная зависимость. При смене движка проверяйте список, ввод Linux
(Wayland и X11) и WGPU отдельно. Для проверки шейдеров нужна та же версия
`naga`, что и у WGPU. Проверки сворачивания кода в `gpui-component`
используют грамматики JSON, Rust и SQL.

```sh
../Proteus-core/scripts/with-forge python3 scripts/test_vendor.py gpui-fast --filter fast::tests::layers_lists
../Proteus-core/scripts/with-forge python3 scripts/test_vendor.py gpui-fast-linux --full
../Proteus-core/scripts/with-forge python3 scripts/test_vendor.py gpui-fast-wgpu --full
../Proteus-core/scripts/with-forge python3 scripts/test_vendor.py gpui-base gpui-component --full
```

Для правок документации проверьте ссылки и `git diff --check`. Для UI
проверьте соответствующее действие в нативном окне на синтетическом чате.
Установку, ярлык и запуск проверяйте на собранной поставке. Сетевой тест
ретранслятора телефона запускается отдельно от локальных проверок.

```sh
python3 scripts/test.py -p proteus-remote --lib -- tests::public_relay_without_direct_transport --ignored --exact
```

Android собирается [отдельно с Rust, GPUI и Android NDK](https://github.com/Proteus-harness/Proteus-android#readme).
Для Desktop Android SDK не нужен.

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

Для этой проверки нужен предыдущий пакет, который ещё создавал физические журналы JSONL и SQLite. Проверяет, что новый агент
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
после перезапуска и отката. Если предыдущий пакет использует старый
протокол компонентов `v3`, добавьте `--previous-component-v3`. Тогда обе
версии читают результаты своими модулями, а несовместимая пара должна
отклонить чтение без изменения записей. Для пакета без отчётов уберите
`--require-previous-reports`.

## Корпуса и измерения

Для UI используйте готовый синтетический чат или генератор из проекта.
Сборка Core для этого не требуется. Сравнивайте release на одинаковых данных,
при одинаковом размере окна и нагрузке. Укажите профиль, состояние кэша,
первый или повторный запуск и фактические измерения. Сохраняйте `target`
и кэши. Сборку и замер приложения запускайте по очереди.

- [От профиля CPU к правке Rust](docs/cpu-profiling.md): как найти дорогой
  участок в release-бинарнике и отличить ускорение функции от ускорения окна.
- «Внешний вид → Интерфейс → FPS-метр» показывает частоту перерисовок
  и пиковое время `Window::draw`. `PROTEUS_FRAME_STATS=1` выводит в stderr
  p50/p95, этапы раскладки и счётчики слоёв. Это время работы приложения.
  Фактический показ кадров монитором проверяется отдельно.
- `PROTEUS_STARTUP_TRACE=1` выводит в stderr записи `PROTEUS_STARTUP` о подготовке
  графики, открытии проекта, HTTP и первой отрисовке. Время `/send-async`
  измеряет принятие сообщения сервером до ответа модели.
- Для сравнения прокрутки есть `GPUI_VIEW_RETENTION=0` и `GPUI_SCROLL_LAYERS=0`.
  Счётчик `list_layer_raster_submissions` учитывает слои с тайлами,
  `list_layer_row_replays` — повторное использование примитивов строк.
  [Устройство рендерера WGPU](vendor/gpui-fast-wgpu/README.proteus.md)
- [Native history](examples/performance/native-history/README.md) измеряет запуск,
  RSS/PSS и CPU на 5 000 и 50 000 сообщений. Для сравнения есть [памятка по ОЗУ](https://github.com/Proteus-harness/Proteus-core/blob/main/docs/development/memory.md)
  и пустое окно `cargo run --release --example gpui_floor` с необязательным `-- --assets`.
- Для задержки при прокрутке **уже открытого** чата запустите Desktop с
  `PROTEUS_OLDER_PAGE_TRACE=1`, сохраните stderr одного запуска, дождитесь
  загрузки чата и прокрутите колёсиком к старым сообщениям. Разбор:
  `python3 scripts/older_page_trace.py < desktop.stderr`.
  Записи показывают время от первого движения колеса вверх до отправки задачи,
  ожидание фонового исполнителя, чтение и разбор ответа, применение страницы
  и попадание первой ненулевой строки страницы в область просмотра GPUI.
  Последнее фиксируется по геометрии после раскладки, не по показу кадра
  композитором. Источники Core и Codex разделены. Автоматическая загрузка при
  запуске и переходы ползунком не учитываются. Если колесо дошло до края
  и вместо нового запроса клиент применил уже запрошенную стартовую страницу,
  разбор помечает её `origin: "startup_prefetch"` и показывает время от колеса
  до применения и до области просмотра. Этапы запроса равны `null`: он мог
  начаться до колеса. Повторные движения вверх сохраняют начало ожидания;
  смена направления, переход и скрытие вкладки его сбрасывают. `null` также
  означает, что этап не наблюдался: ответ может быть ошибкой, отмениться
  или не дать видимой строки. Без отправки задачи или применения стартовой
  страницы записи не будет. Не более 128 попыток на процесс, без текста чата,
  путей и идентификаторов сессий. Для отчёта передавайте
  только результат разбора, а не исходный stderr: другие сообщения в нём
  не придерживаются этого формата.

- [Прокрутка чата](examples/chat_scrolling/README.md) и
  [HTTP API работающей команды](examples/performance/agent-terminal/README.md)
  проверяются отдельно. Для ползунка с разными высотами строк есть два запуска в нативном окне.

```sh
cargo run --locked --release --example history_scrollbar -- \
  --verify build/verification/history-scrollbar-native.json
cargo run --locked --release --example history_scrollbar -- \
  --mixed-heights --probe build/verification/history-scrollbar-motion.json
```

[Build cost](examples/performance/build-cost/README.md) измеряет время, CPU,
память и размер поставки для выбранных компонентов. Локальные скрипты
по умолчанию используют около 40% CPU и памяти. `PROTEUS_BUILD_SHARE=70`
увеличивает долю до 70%, `PROTEUS_BUILD_SHARE=100` снимает ограничение.
Для повторных сборок клиента важен кэш [incremental и codegen units](https://doc.rust-lang.org/cargo/reference/profiles.html#codegen-units).
Повтор без правок проверяет только актуальность артефактов.
`scripts/test_release_build_commit.py` проверяет обновление штампа Git.

## Релиз

[GitHub Actions](.github/workflows/release.yml) запускаются вручную и при
публикации тегов `v*` в Desktop. Ручной запуск с флагом `build` готовит архивы
и проверяет их без публикации. Для выпуска тег должен совпадать с версией
Desktop, Core и комплекта Modules. Версии отдельных модулей независимы.

`scripts/release.py prepare` берёт закреплённые ревизии независимо от локальных
каталогов. После проверок и полной сборки `scripts/release.py smoke` распаковывает
архив в другой каталог. В изолированном HOME проверяются запуск CLI, версия
Desktop, тестовая модель, запись файла, хуки, доступ к HTTP, восстановление
сессии и расширения. Окно и реальное подключение к модели требуют отдельной
проверки. Для уже собранной папки есть `python3 scripts/test_portable_hooks.py build/Proteus`.

В `build/release/` находятся архивы приложения, символов и исходников,
`release-sources.json`, `release-smoke.json`, `LICENSES.txt` и `SHA256SUMS`.
Для запуска достаточно архива приложения.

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

## Происхождение изменений

История клиента сохранена из Proteus-agent (сейчас Proteus-core).
Выборочная сборка адаптирована из `Qweasd123tg/proteus-modules-dot`,
каталог `build-speed`, ревизия `ea7409b30edec9a84a842a36d6ec56d0fbdd3059`.
Из того же проекта перенесены обработка потока событий и корня снимка
([PR #28](https://github.com/Qweasd123tg/proteus-modules-dot/pull/28)),
настройки подсказок и ограниченное превью полей
([PR #75](https://github.com/Qweasd123tg/proteus-modules-dot/pull/75),
[PR #76](https://github.com/Qweasd123tg/proteus-modules-dot/pull/76),
`f272d8ead883906e85549a56136f071885c987b7`), а также отложенная подготовка
полного вывода инструмента ([PR #80](https://github.com/Qweasd123tg/proteus-modules-dot/pull/80),
`9616d3b3bfb3d01d4b7d9daffcf9c040cdf9272d`).
