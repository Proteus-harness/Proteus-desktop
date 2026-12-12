# Native: длинная история, запуск и память

Постоянный Linux-стенд запускает настоящий release Desktop и его дочерний Core
на синтетической canonical history. Для каждого размера и повтора создаётся
отдельный config/cache: сначала открытие без прикладного read-cache, затем новый
процесс с сохранёнными cache/preferences. Кэш ОС не сбрасывается.

Для UI-изменений используйте готовые Core, модули, расширения и уже
собранный `session_index_fixture`. Стенд получает их явными путями и сам не
собирает Core. Найдите готовый seeder в сохранённых артефактах или
`Proteus-core/target/release/examples/session_index_fixture`; пересборка
Desktop не требует его обновления. Для ручной проверки можно использовать
ранее созданные синтетические чаты. Этот runner создаёт собственные корпуса
через готовый seeder, поэтому не направляйте его на реальные сессии.

Обновление только клиента, из Proteus-desktop:

```sh
python3 scripts/portable.py --no-archive
# либо взять готовый runtime из другой поставки:
python3 scripts/portable.py --base /absolute/ready/Proteus --no-archive
```

Если нужного seeder нет, не запускайте сборку Core автоматически. Целевая
сборка генератора оправдана, когда изменён его код/формат истории и требуется
новый корпус, либо владелец явно поручил получить новую fixture таким способом.
Тогда команда из Proteus-core:

```sh
CARGO_BUILD_JOBS=2 cargo build --locked --release -p proteus-core --example session_index_fixture
```

Сохраните до обновления всю готовую portable-папку вместе с executable,
runtime-assets и provenance. Для сравнения нужны одинаковые обычные release
profiles, Core, seeder, modules, extensions и параметры корпуса; меняйте только
исследуемые компоненты. Профиля `--fast` больше нет. Корпус содержит
5 000/50 000 отдельных сообщений, а не многократную замену одного сообщения.
`--text-repeats 4` задаёт примерно 1,96/19,69 МБ UTF-8 текста плюс canonical metadata.
Выбор компонентов и отдельный замер стоимости сборки описаны в
[BUILDING.md](../../../BUILDING.md) и
[build-cost](../build-cost/README.md).

На niri используйте `background-gui`: создайте собственный display командой
`bgui.py start`, откройте read-only watcher через `bgui.py watch SESSION`,
затем запустите скрипт **внутри** этого display:

```sh
python3 /absolute/background-gui/scripts/bgui.py run SESSION --cwd /absolute/Proteus-desktop -- \
  python3 /absolute/Proteus-desktop/examples/performance/native-history/run.py \
  --native /absolute/after/proteus-native \
  --core /absolute/after/proteus \
  --module /absolute/after/proteus-reference-module \
  --seeder /absolute/session_index_fixture \
  --extensions /absolute/Proteus-desktop/build/Proteus/share/extensions \
  --core-source /absolute/Proteus-core \
  --output /absolute/Proteus-desktop/build/performance/native-after \
  --messages 5000 50000 --repeats 3 --settle 5 --idle 5 \
  --bgui-session SESSION --bgui /absolute/background-gui/scripts/bgui.py
```

Для истории, которая росла постепенно, передайте `--messages 50000 --append-chunk-rows 782`.
Генератор запишет 64 отдельных Append, а стенд сверит их число с журналом.

При `--messages N --model-history-rows M` модель сохраняет последние M сообщений.
Если журнал подтверждает сжатие (`seed_compaction`), даже при M = N в ленте
должно быть N + 1 строк. Последняя — системное уведомление «Контекст автоматически
сжат» без ID. Стенд сверяет ID и текст до 49 сообщений перед ним. В отчёте
`messages` остаётся равным N, а `snapshot_validation.messages` учитывает уведомление.

Повторите для `before` в новом output. Существующие output/case не
перезаписываются. По окончании остановите собственный display через
`bgui.py stop SESSION`. Пользовательские sessions/config не используются.

В output остаются SHA256 executables и исходников стенда, параметры, синтетические journals,
непрерывные `samples.jsonl`, native startup traces, инвентарь окна, screenshot
и `report.json`. После измерения каждый запуск проверяет через SSE точный
session ID, число строк по курсору, текст и ID последних 50 строк с учётом уведомления.
Canonical journal и blobs должны остаться побайтно неизменными.
Не пересобирайте проверяемую поставку поверх неё в ходе серии. До генерации корпуса
и по границам каждого открытия стенд сверяет файловые идентификаторы, размеры и
метки времени пяти программ и исходников из манифеста. Если, например, хранилище
заменили при перезапуске, результат этого открытия не публикуется как успешный.
Это проверка на границах, не блокировка файлов. Каталог расширений в неё не входит.
Runner включает `PROTEUS_STARTUP_TRACE=1`: для `PROTEUS_HISTORY` клиент
обходит удерживаемые строки и вложенные tool args/metadata, чтобы посчитать
`payload_bytes`. Без этой opt-in трассировки диагностический обход не нужен
и не выполняется; обязательный подсчёт для ограничения history-cache остаётся.
Сравнивайте запуски с одинаковым режимом трассировки. Этот trace-enabled стенд
не измеряет выигрыш от пропуска диагностического обхода в обычном запуске;
устранение работы видно в исходниках, а численное ускорение из него не следует.
Измеряются RSS, PSS, SwapPss, private memory, CPU, IO и sampled peak всего
дерева: GUI, backend, modules, extensions. Сам sampler, compositor и observer
в сумму приложения не входят. 100% CPU означает одно логическое ядро.
В `report.json` поля `pss_anon_kib`, `pss_file_kib` и `pss_shmem_kib`
показывают медиану PSS анонимных страниц, файловых отображений и общей памяти (shmem) в покое
для всего дерева и каждой группы. Если в период измерения у работающего
процесса отсутствовало соответствующее поле ядра, медиана отмечается `null`.

Readiness разделена на `backend.ready`, `window.create`,
`chat.snapshot.applied`, `chat.transcript.render`. Последняя отметка означает
первый render непустой истории, а не подтверждение presented frame GPU.
Внешнее время наблюдения readiness ограничено сверху интервалом опроса.
Память после settle считается медианой всех idle samples. Обе оценки idle CPU
используют только интервалы, целиком относящиеся к idle; переходный интервал
не учитывается. Если таких интервалов нет, показатели idle CPU равны null,
а idle_cpu_interval_count равен 0. Peak является нижней оценкой по выборкам. Сумма RSS дважды
считает shared pages; основной показатель — PSS вместе с отдельно показанным
SwapPss. Ошибка readiness, неполный `/proc`, превышение RAM-порога или
изменение journal завершают запуск ошибкой с сохранением частичных samples.

Этот сценарий не запускает model turns и не измеряет десять субагентов:
для этого существует [Core history-scale](../../../../Proteus-core/examples/performance/history-scale/README.md).

Классификация процессов включает Rust-бинарники внутри каталога расширений
и их Node worker. Целевая проверка: `python3 examples/performance/native-history/test_runner.py`.

По умолчанию readiness требует `chat.transcript.layout`: ненулевая строка
пересекает видимую область ленты. Это ловит схлопнувшуюся обёртку, которую
ранний вызов render не замечает. Для старого baseline без этого marker укажите
`--readiness render` и проверьте сохранённый screenshot. Layout также не является
подтверждением presented GPU frame.

Для разбора уже сохранённого агрегированного `report.json` без нового запуска:

```sh
python3 examples/performance/native-history/phase_summary.py /path/to/run/report.json > phase-summary.json
```

Сводка группирует размеры, состояния кэша и заданный размер активной истории.
Разницы вычисляются внутри одного запуска по одним часам трассы Desktop, затем
выводятся число наблюдений и пропусков, медиана и диапазон. Отсутствующие
или обратные интервалы не восстанавливаются из других меток.
`workspace.boot.applied` и `chat.snapshot.applied` отмечают начало применения
данных рабочей области и snapshot, а не завершение. Отдельная метка
`chat.saved_tail.applied` относится к раннему сохранённому хвосту. Первый layout
по-прежнему не означает показ кадра. Внешний опрос готовности в этой сводке
не используется.

Чтобы выяснить, **кто занимал память в момент общего пика**, не суммируйте
максимумы отдельных групп. После запуска (в том числе по старым сохранённым
samples) можно открыть один законченный случай или сравнить два:

```sh
python3 examples/performance/native-history/peak_memory.py \
  /path/before/rows-50000-repeat-0/first /path/after/rows-50000-repeat-0/first
```

Скрипт выбирает **одну** выборку с наибольшим PSS дерева (при равенстве первую),
сверяет её с итогом случая и показывает память каждой группы именно в этой
выборке. Для второго случая приведены разницы «после минус до» в КиБ, отдельно
для общего пика и медианы в простое. PSS anon/file/shmem разбивают PSS по
типу страниц; private описывает владение страницами и с ними **не складывается**.
Поле, недоступное на ядре, остаётся null. Сравнивайте попарно одинаковые
корпуса, профили, окружения, интервал наблюдения и параметры settle/idle для
нескольких повторов. Парное сравнение требует `manifest.json` в корне каждого
прогона. Оно
отклоняет разные размеры текста и порций Append, критерии готовности,
интервалы наблюдения, исходники стенда и бинарники генератора данных.
Хэши сравниваемых компонентов показаны в выводе; отличия между версиями
не запрещены. Сравнение не подтверждает одинаковость комплекта расширений
или состояния машины. Одиночный случай можно посмотреть без манифеста.
Это нижняя оценка пика по выборкам, не VRAM и не точный мгновенный пик. Скрипт не перезапускает клиент и не выводит argv.
