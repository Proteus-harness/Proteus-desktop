# Proteus Desktop

Нативный клиент Proteus для Linux. В одном окне можно общаться с агентом,
смотреть изменения в Git, открывать файлы и терминал. Задачи выполняет
[Proteus Core](https://github.com/Proteus-harness/Proteus-core), который входит в поставку.

Перед обновлением прочитайте [что изменилось](CHANGELOG.md) и сохраните копию профилей.
Версия 0.2.0 использует новый протокол. Обновляйте приложение, модули и расширения вместе.

## Установка и обновление

Linux x86_64, glibc 2.39+, Python 3.11+ и curl. Установка для текущего пользователя
из [выпусков GitHub](https://github.com/Proteus-harness/Proteus-desktop/releases)
включает предварительные версии. Компилятор и sudo не нужны.

```sh
curl -fsSL https://raw.githubusercontent.com/Proteus-harness/Proteus-desktop/main/install.sh | sh
proteus-native
```

Для одного терминала замените `| sh` на `| sh -s -- --cli`. Запуск — `proteus tui`.
Команды устанавливаются в `~/.local/bin`. Добавьте эту папку в PATH, если требуется.

```sh
proteus update --check
proteus update
proteus rollback
```

[Локальная установка, версии и откат](docs/distribution.md) ·
[Код установщика](scripts/install.py)

## Portable

Скачайте из [релизов](https://github.com/Proteus-harness/Proteus-desktop/releases)
архив `Proteus-<версия>-linux-x86_64.tar.gz` для Linux x86_64 с glibc 2.39+.
Распакуйте его и выполните из папки `Proteus` одну из команд.

```sh
./proteus-native --choose-workspace
./proteus-native /path/to/project
```

Для запуска нужны Python 3, GNU `cp` с `--update=none` и системные библиотеки
GPUI. Git, ripgrep, bubblewrap и Node.js для соответствующих инструментов
устанавливаются отдельно. `./install-shortcut` добавляет ярлык в меню приложений.
После переноса папки запустите эту команду снова. Для удаления ярлыка
используйте `./install-shortcut --remove`.

При обновлении со старых профилей проверьте [хранилище чатов](docs/usage.md#хранилище-чатов-при-обновлении).
Смена формата профиля сама по себе не переносит историю.

## Первый чат

Откройте папку проекта. В настройках (`Ctrl+,`) настройте подключение на странице
«Провайдеры», выберите модель на странице «Модели» и сохраните профиль.
Создайте чат через `Ctrl+N` и отправьте задачу. Модель и разрешения текущего
чата можно менять над полем ввода.

- [Проекты, профили, клавиши и терминал](docs/usage.md)
- [Управление с Android](docs/usage.md#управление-с-android) · [Скачать APK](https://github.com/Proteus-harness/Proteus-android/releases)
- [Демонстрация операций Core вне чата](docs/usage.md#задачи-вне-чата)

[Варианты установки, совместимость и обновление отдельных пакетов](docs/distribution.md)

## Расширения без пересборки

Откройте «Настройки → Каталог» или установите ZIP в «Расширения →
Управление расширениями». Расширения запускаются отдельными процессами.
Устанавливайте пакеты из доверенных источников.
[Устройство пакета и пример](docs/extensions.md) · [Публичный протокол](https://github.com/Proteus-harness/Proteus-desktop-extensions/blob/main/PROTOCOL.md)

## Сборка на Linux

Из корня репозитория после [подготовки зависимостей](BUILDING.md) запустите
`python3 scripts/portable.py --full --pinned --no-archive`, затем
`./build/Proteus/proteus-native`. Для [локальной сборки с Forge](BUILDING.md#сборка-с-forge)
папка результата — `build/Proteus-Forge`.

[Обновление компонентов](BUILDING.md#выбор-компонентов) ·
[Запуск и проверки](BUILDING.md#запуск-и-проверки) ·
[Дизайн интерфейса](DESIGN.md) · [Рабочие области чатов](docs/chat-workspaces.md)

## Лицензия

Приложение содержит код из [Zed](https://github.com/zed-industries/zed).
Desktop и крейты `diff`, `tabs`, `terminal`, `remote` распространяются под
[GPL-3.0-or-later](LICENSE-GPL), `client-common` и `codex-client` — под
[Apache-2.0](LICENSE-APACHE). Core и Modules — отдельные программы под MIT.
Лицензии компонентов и уведомления входят в `share/licenses/`.
