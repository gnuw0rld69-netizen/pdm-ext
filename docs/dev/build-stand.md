# Сборка на уже установленном стенде PDM

Стенд — это машина, где PDM уже установлен и отвечает на порту 8443. Исходники собираются рядом, готовые пакеты ставятся поверх установленных. Каталог `/usr` не заменяется деревом git.

Мост создания VM вшит в бинарь API и в веб-интерфейс. Одного копирования `extensions/vm-create` недостаточно: без новых пакетов пункт Extensions и `/ext` не появятся.

Версию `1.2.1` не поднимать. `debian/rules` сравнивает её с `debian/changelog`.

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

`apt build-dep ui` на стенде не работает: в источниках нет строк `deb-src`. Зависимости интерфейса ставятся так:

```bash
cd /root/pdm-ext/ui
missing=$(dpkg-checkbuilddeps 2>&1 | sed -n 's/.*Unmet build dependencies: //p')
if [ -n "$missing" ]; then apt install -y $missing; fi
```

После сборки файл `proxmox-devel.sources` можно удалить, чтобы `apt upgrade` не подтягивал devel-пакеты.

## 3. Пакеты ядра и интерфейса

```bash
cd /root/pdm-ext
make deb
```

`make deb` собирает API и UI. Каталог `extensions/` копируется в дерево сборки, потому что `server` ссылается на него путём. В пакет ядра страницы расширений не входят: их версия не должна совпадать с `1.2.1`.

На выходе рядом с исходниками появятся:

- `proxmox-datacenter-manager_1.2.1_*.deb`
- `proxmox-datacenter-manager-ui_1.2.1_*.deb`

Точные имена смотреть через `ls *.deb`.

## 4. Установка поверх стенда

Локальная сборка имеет ту же версию, что и пакет из репозитория. Следующий `apt upgrade` затрёт бинарь ядра и снова уберёт мост. Перед установкой пакеты лучше удержать:

```bash
apt-mark hold proxmox-datacenter-manager proxmox-datacenter-manager-ui
dpkg -i proxmox-datacenter-manager_1.2.1_*.deb proxmox-datacenter-manager-ui_1.2.1_*.deb
systemctl restart proxmox-datacenter-api proxmox-datacenter-privileged-api
```

Если `dpkg` попросит зависимости, не обходить это через `--force`. Сначала `apt install -f`, потом повторить `dpkg -i`.

Проверка после рестарта:

```bash
curl -kfsS https://127.0.0.1:8443/api2/json/version
journalctl -u proxmox-datacenter-api -n 40 --no-pager
```

Браузер нужно обновить с очисткой кэша: интерфейс — отдельный пакет, старый WASM останется в кэше.

## 5. Расширение создания VM

Утилита `pdm-ext` в пакет ядра не входит. Собрать её тем же компилятором стенда:

```bash
cd /root/pdm-ext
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

`enable` пишет только `/etc/proxmox-datacenter-manager/extensions.d/vm-create.toml`. `remotes.cfg` и ACL не меняются. Демон подхватывает drop-in на следующем запросе `/ext`, рестарт для этого шага не обязателен.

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
