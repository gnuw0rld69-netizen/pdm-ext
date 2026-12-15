# Сборка на уже установленном стенде PDM

Стенд — это машина, где PDM уже установлен и отвечает на порту 8443. Исходники собираются рядом, готовые пакеты ставятся поверх установленных. Каталог `/usr` не заменяется деревом git.

Мост создания VM вшит в бинарь API и в веб-интерфейс. Одного копирования `extensions/vm-create` недостаточно: без новых пакетов пункт Extensions и `/ext` не появятся.

Версию `1.2.1` не поднимать. `debian/rules` сравнивает её с `debian/changelog`.

Собрать архив для переноса на прод, не ставя его на стенд:

```bash
./scripts/build-stand-packages.sh
```

Скрипт кладёт `/root/pdm-update/pdm-update-1.2.1.tar.gz`. На проде архив распаковывается и запускается `./install.sh` из него. Комментарии в скрипте на английском.

## Что понадобится

- Debian trixie, те же репозитории, из которых ставился PDM. На macOS эта инструкция не выполняется.
- root по SSH.
- Свободное место под `target/` (несколько гигабайт).

Проверка, что стенд живой:

```bash
systemctl is-active proxmox-datacenter-api proxmox-datacenter-privileged-api
curl -kfsS https://127.0.0.1:8443/api2/json/version
```

## 1. Исходники и компилятор

Не клонировать поверх `/usr/share`. Отдельный каталог:

```bash
apt update
apt install -y git build-essential cargo rustc dh-cargo lintian pkg-config libssl-dev
git clone https://github.com/gnuw0rld69-netizen/pdm-ext.git /root/pdm-ext
cd /root/pdm-ext
```

На установленном стенде PDM 1.2 обычно нет `cargo`: стоит только готовый пакет. Debian trixie даёт `rustc` 1.85. Пакеты из devel на момент сборки уже требуют новее: и 1.85, и 1.88 недостаточны (`proxmox-io` 1.3.0 не собирается на 1.88). Ставится текущий stable через rustup, системный `/usr/bin/cargo` не удаляется:

```bash
curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | \
  sh -s -- -y --default-toolchain stable --profile minimal
. /root/.cargo/env
rustup default stable
rustc --version
```

`dpkg-buildpackage` подменяет `CARGO_HOME`, и прокси из `~/.cargo/bin` тогда не видит toolchain. В `PATH` нужен каталог самого toolchain, не прокси rustup:

```bash
export PATH="/root/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
hash -r
rustc --version
```

Повторная сборка: `git pull` в том же каталоге.

## 2. Репозиторий devel

Репозиторий `pdm-no-subscription` содержит только собранные пакеты. Пакетов `librust-proxmox-*-dev` и `librust-pve-api-types-*-dev` в нём нет, поэтому `apt build-dep .` без devel завершается ошибкой `not installable`.

Добавить официальный devel и поставить зависимости ядра:

```bash
cat > /etc/apt/sources.list.d/proxmox-devel.sources << 'EOF'
Types: deb
URIs: http://download.proxmox.com/debian/devel
Suites: trixie
Components: main
Signed-By: /usr/share/keyrings/proxmox-archive-keyring.gpg
EOF
apt update
cd /root/pdm-ext
apt build-dep -y .
```

`apt build-dep ui` на стенде не работает: в источниках нет строк `deb-src`. Зависимости интерфейса в репозитории готовых пакетов PDM тоже нет. Их надо поставить из devel до `make deb`, иначе ядро соберётся, а UI остановится на `unmet build dependencies`:

```bash
cd /root/pdm-ext/ui
dpkg-checkbuilddeps || apt install -y $(dpkg-checkbuilddeps 2>&1 | sed -n 's/.*Unmet build dependencies: //p')
dpkg-checkbuilddeps
```

На стенде не хватало `esbuild`, `proxmox-wasm-builder`, `rust-grass` и крейтов `yew` / `pwt` / `proxmox-yew-comp`. Вместе с ними devel поднимает системные `rustc` и `cargo` с Debian 1.85 до backport (на этой сборке 1.94). Для ядра этого всё равно мало: его по-прежнему собирает rustup stable, поставленный выше.

`make -C ui deb` сам делает `git submodule update --init` для `ui/pwt-assets`. Нужен доступ к `git://git.proxmox.com`.

Интерфейс собирается системным `rustc` из devel, не rustup. Пакет `libstd-rust-dev-wasm32` ставит цель `wasm32-unknown-unknown` только для `/usr/bin/rustc`. Если в `PATH` раньше стоит `~/.rustup/toolchains/.../bin`, `proxmox-wasm-builder` падает с `can't find crate for core`. Перед UI:

```bash
unset RUSTC
export PATH="/usr/bin:$PATH"
hash -r
rustc --version
```

`debian/rules` интерфейса включает fat LTO и `codegen-units = 1`. На 8 ГБ без swap `rustc` получает SIGKILL. Перед сборкой UI нужен swap и один поток:

```bash
if [ ! -f /swapfile ]; then
  fallocate -l 8G /swapfile
  chmod 600 /swapfile
  mkswap /swapfile
fi
swapon /swapfile
export DEB_BUILD_OPTIONS=parallel=1
make -C ui deb
```

Штатного swap на 4 ГБ не хватило: `rustc` всё равно получил SIGKILL. Файл `/swapfile` добавляется поверх него.

После сборки файл `proxmox-devel.sources` можно удалить, чтобы `apt upgrade` не подтягивал devel-пакеты.

## 3. Пакеты ядра и интерфейса

```bash
cd /root/pdm-ext
make deb
```

`make deb` собирает API, затем UI. Каталог `extensions/` копируется в дерево сборки, потому что `server` ссылается на него путём. В пакет ядра страницы расширений не входят: их версия не должна совпадать с `1.2.1`.

Если UI упал на зависимостях, пакеты ядра уже лежат рядом с исходниками. После `apt install` недостающего достаточно повторить только интерфейс, не собирая API заново:

```bash
make -C ui deb
```

На выходе:

- `proxmox-datacenter-manager_1.2.1_amd64.deb` рядом с исходниками
- `ui/proxmox-datacenter-manager-ui_1.2.1_amd64.deb`

`make -C ui deb` кладёт пакет интерфейса в `ui/`, не в корень репозитория.

## 4. Установка поверх стенда

Локальная сборка имеет ту же версию, что и пакет из репозитория. Следующий `apt upgrade` затрёт бинарь ядра и снова уберёт мост. Перед установкой пакеты лучше удержать:

```bash
apt-mark hold proxmox-datacenter-manager proxmox-datacenter-manager-ui
dpkg -i proxmox-datacenter-manager_1.2.1_amd64.deb ui/proxmox-datacenter-manager-ui_1.2.1_amd64.deb
systemctl restart proxmox-datacenter-api proxmox-datacenter-privileged-api
```

Если `dpkg` попросит зависимости, не обходить это через `--force`. Сначала `apt install -f`, потом повторить `dpkg -i`.

Проверка после рестарта:

```bash
systemctl is-active proxmox-datacenter-api proxmox-datacenter-privileged-api
journalctl -u proxmox-datacenter-api -n 40 --no-pager
```

`/api2/json/version` без билета отвечает `401`. Это не признак упавшего демона: в журнале должно быть `service ready and listening`.

Браузер нужно обновить с очисткой кэша: интерфейс — отдельный пакет, старый WASM останется в кэше.

## 5. Расширение создания VM

Утилита `pdm-ext` в пакет ядра не входит. Её собирает системный `cargo` после установки devel, не rustup: отдельная сборка не подхватывает фичи `tokio`, которые ядро включает через свой пакет. В `pdm-ext-manager` фича `sync` указана явно, иначе `tokio::sync::Mutex` не виден.

```bash
cd /root/pdm-ext
unset RUSTC CARGO_HOME
export PATH="/usr/bin:$PATH"
cargo build --manifest-path extensions/pdm-ext-cli/Cargo.toml --release
install -m755 extensions/target/release/pdm-ext /usr/local/sbin/pdm-ext
```

Страница и манифест:

```bash
install -dm755 /usr/lib/pdm/extensions/vm-create/ui
install -m644 extensions/vm-create/extension.toml /usr/lib/pdm/extensions/vm-create/extension.toml
install -m644 extensions/vm-create/ui/index.html /usr/lib/pdm/extensions/vm-create/ui/index.html
pdm-ext enable vm-create --root /usr/lib/pdm/extensions/vm-create
pdm-ext list
pdm-ext check
```

`enable` пишет только `/etc/proxmox-datacenter-manager/extensions.d/vm-create.toml`. `remotes.cfg` и ACL не меняются. Демон подхватывает drop-in на следующем запросе `/ext`, рестарт для этого шага не обязателен. На стенде `pdm-ext check` после этого шага напечатал `1 extension(s) ok`.

В интерфейсе пункт Extensions виден при `System.Audit` или `Resource.Audit`. Создание машины дополнительно требует `Resource.Create` на этом удалённом узле. Старт после создания требует `Resource.PowerManagement` на новой машине.

## Откат

Вернуть пакеты репозитория и снять удержание:

```bash
apt-mark unhold proxmox-datacenter-manager proxmox-datacenter-manager-ui
apt install --reinstall proxmox-datacenter-manager proxmox-datacenter-manager-ui
systemctl restart proxmox-datacenter-api proxmox-datacenter-privileged-api
```

Каталог `/usr/lib/pdm/extensions` и drop-in можно оставить: старый демон их не читает. Удаление:

```bash
pdm-ext disable vm-create
rm -rf /usr/lib/pdm/extensions/vm-create
```
