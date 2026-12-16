.. _create_vm_api:

create_vm API
=============

Модуль ``create_vm`` создаёт и клонирует QEMU-гость на уже подключённом
Proxmox VE remote. Страница расширения не получает токен remote: вызов
на узел делает сам PDM, после проверки привилегии вызывающего.

Те же методы перечислены в просмотрщике
``/docs/api-viewer/index.html`` в дереве ``/ext/create_vm/``. Служебные
пути ``/ext/{id}/api/{a}`` … ``{f}`` и ``/ext/{id}/ui/{a}`` … ``{f}``
в просмотрщик не входят: это шов для страницы и чужих расширений, не
API модуля.

Базовый URL
-----------

Все вызовы ниже имеют префикс:

.. code-block:: text

   https://<pdm>:8443/api2/json/ext/create_vm

``json`` можно заменить на ``extjs``. Ответ ``extjs`` обёрнут в
``{"data": ...}``.

Идентификатор расширения в пути фиксирован: ``create_vm``. Модуль
должен быть включён (``pdm-ext enable create_vm``) и в манифесте
должен быть ``bridge = "pve-qemu-create"``. Иначе создание вернёт
``403``.

Аутентификация
--------------

Нужна обычная сессия PDM: cookie ``PDMAuthCookie``.

Методы ``POST`` защищённые. Кроме cookie нужен заголовок
``CSRFPreventionToken``. Токен лежит в ``Proxmox.CSRFPreventionToken``
страницы PDM и, после входа, в ``sessionStorage`` под ключом
``CSRFToken``. Без заголовка API отвечает ``401 authentication failed``
(``missing CSRF prevention token``).

Токен remote в запрос не кладётся и расширению не отдаётся.

Привилегии
----------

Открытие страницы требует ``Resource.Audit`` (это ``access`` манифеста).
Каждый вызов проверяет привилегию ещё раз:

.. list-table::
   :header-rows: 1
   :widths: 28 72

   * - Вызов
     - Привилегия
   * - ``GET /remotes``, ``GET /settings``
     - привилегия расширения, для ``create_vm`` это ``Resource.Audit``
   * - ``GET /nodes``, ``/nextid``, ``/storages``, ``/networks``, ``/content``
     - ``Resource.Audit`` на ``/resource/{remote}``
   * - ``POST /create``, ``POST /clone``
     - ``Resource.Create`` на ``/resource/{remote}``
   * - ``POST /start``
     - ``Resource.PowerManagement`` на ``/resource/{remote}/guest/{vmid}``
   * - ``POST /settings``
     - ``Resource.Modify`` на каком-либо ресурсе или ``System.Modify``

Привилегия на одну уже существующую VM не даёт создать гостя на remote.

Общие ошибки
------------

.. list-table::
   :header-rows: 1
   :widths: 12 88

   * - Код
     - Когда
   * - ``401``
     - нет сессии или у ``POST`` нет ``CSRFPreventionToken``
   * - ``403``
     - нет привилегии, или у расширения нет моста ``pve-qemu-create``
   * - ``400``
     - неверное имя, VMID вне ``100`` … ``999999999``, запрещённый параметр
   * - ``404``
     - расширение ``create_vm`` не установлено
   * - ``409``
     - расширение выключено или несовместимо с ядром
   * - ``502``
     - remote не ответил или вернул ошибку

Имена ``remote``, ``node`` и ``storage``: 1–64 символа, латиница, цифры,
``.``, ``_``, ``-``, первый символ буква или цифра.

``GET /ext``
------------

Список установленных расширений. Не часть дерева ``create_vm``, но по
нему страница находит модуль.

Привилегия: ``System.Audit`` или ``Resource.Audit``.

Каждый элемент:

.. code-block:: json

   {
     "id": "create_vm",
     "name": "Create VM",
     "version": "0.1.0",
     "enabled": true,
     "access": "Resource.Audit",
     "ui": true,
     "compatible": true,
     "running": false,
     "source": "packaged"
   }

``error`` есть только если модуль не загрузился.

``GET /ext/create_vm``
----------------------

Один элемент того же вида, что в списке. ``404``, если id неизвестен.

Страница
--------

``GET /api2/json/ext/create_vm/ui`` отдаёт ``ui/index.html``. Это не
метод управления и в просмотрщике API не описан.

``GET /remotes``
----------------

PVE-remote, которые этот вход может видеть. Выключенные и не-PVE не
входят. Remote попадает в список, если есть ``Resource.Audit`` на нём
или на чём-то ниже него.

Ответ:

.. code-block:: json

   [{"id": "nl-nl1-srv-pve-08"}]

Токена в объекте нет.

``GET /nodes?remote=``
----------------------

Узлы remote. Ответ — список PVE, у каждого элемента есть ``node``.

Параметры:

* ``remote`` (обязателен) — id remote.

``GET /nextid?remote=&node=``
------------------------------

Следующий свободный VMID.

Не ниже ``vmid_start`` из настроек (по умолчанию ``100``). Занятые id
кластера пропускаются. Если передан ``node``, учитываются и гости QEMU
и LXC этого узла.

PVE ``cluster/nextid?vmid=N`` здесь не вызывается: этот параметр
проверяет, что свободен именно ``N``, и не ищет следующий номер. Занятый
``100`` поэтому не ошибка, а повод взять ``101`` или дальше.

Параметры:

* ``remote`` (обязателен).
* ``node`` (необязателен).

Ответ — целое число, например ``151``.

``GET /storages?remote=&node=``
-------------------------------

Хранилища узла, как их отдаёт PVE. Поле ``content`` говорит, есть ли
``images`` или ``iso``. Выключенные хранилища отфильтровывает страница,
не этот метод.

Параметры: ``remote``, ``node``.

``GET /networks?remote=&node=``
-------------------------------

Мосты узла (``type=any_bridge``). У элемента есть ``iface``, например
``vmbr0``.

Параметры: ``remote``, ``node``.

``GET /content?remote=&node=&storage=&content=``
------------------------------------------------

Тома одного хранилища.

Параметры:

* ``remote``, ``node``, ``storage`` — обязательны.
* ``content`` — ``iso``, ``vztmpl`` или ``import``. По умолчанию ``iso``.

В ответе используйте ``volid``, например ``local:iso/debian.iso``.
Голое имя файла в ``ide2`` не отправляйте: страница сама собирает
``{storage}:iso/{name}.iso``.

``GET /settings``
-----------------

Общие значения по умолчанию этого PDM, не личные настройки пользователя.
Файл: ``/var/lib/proxmox-datacenter-manager/vm-create.json``.

.. code-block:: json

   {
     "vmid_start": 100,
     "disk_storage": "local-lvm",
     "iso_storage": "local",
     "bridge": "vmbr0"
   }

Пустая строка значит «значения по умолчанию нет». ``disk_storage``,
``iso_storage`` и ``bridge`` страница подставляет только если такое имя
есть на выбранном узле.

``POST /settings``
------------------

Записывает те же четыре поля. Защищённый метод: нужен
``CSRFPreventionToken``.

.. code-block:: json

   {
     "vmid_start": 200,
     "disk_storage": "local-lvm",
     "iso_storage": "local",
     "bridge": "vmbr0"
   }

Пропущенное поле сохраняется пустым, кроме ``vmid_start``: если его нет,
записывается ``100``. ``vmid_start`` обязан быть от ``100`` до
``999999999``. Имена хранилищ и моста, если не пустые, проходят ту же
проверку, что и ``node``.

Ответ — сохранённый объект.

``POST /create``
----------------

Создаёт QEMU-гость: ``POST /nodes/{node}/qemu`` на remote.

Защищённый метод. Нужны ``Resource.Create`` и ``CSRFPreventionToken``.

.. code-block:: json

   {
     "remote": "nl-nl1-srv-pve-08",
     "node": "pve1",
     "auto_vmid": true,
     "params": {
       "name": "web",
       "memory": 2048,
       "cores": 2,
       "sockets": 1,
       "ostype": "l26",
       "scsihw": "virtio-scsi-single",
       "scsi0": "local-lvm:32",
       "ide2": "local:iso/debian.iso,media=cdrom",
       "net0": "virtio,bridge=vmbr0",
       "boot": "order=scsi0;ide2"
     }
   }

Параметры верхнего уровня:

* ``remote``, ``node`` — обязательны.
* ``auto_vmid`` — необязателен. Если ``true`` и в ``params`` нет
  ``vmid``, PDM подставляет следующий свободный id, как ``GET /nextid``.
  Если ``vmid`` уже передан, он не перезаписывается.
* ``params`` — объект разрешённых параметров QEMU. Без единого
  параметра запрос отклоняется.

Ответ:

.. code-block:: json

   {
     "remote": "nl-nl1-srv-pve-08",
     "node": "pve1",
     "vmid": 151,
     "upid": "UPID:pve1:..."
   }

``upid`` — задача PVE, не задача PDM.

Разрешённые ключи ``params``
~~~~~~~~~~~~~~~~~~~~~~~~~~~~

Фиксированные:

``agent``, ``balloon``, ``bios``, ``boot``, ``bootdisk``, ``cicustom``,
``cipassword``, ``citype``, ``ciupgrade``, ``ciuser``, ``cores``,
``cpu``, ``cpulimit``, ``cpuunits``, ``description``, ``efidisk0``,
``keyboard``, ``kvm``, ``machine``, ``memory``, ``name``, ``nameserver``,
``numa``, ``onboot``, ``ostype``, ``protection``, ``scsihw``,
``searchdomain``, ``sockets``, ``sshkeys``, ``startup``, ``storage``,
``tablet``, ``tags``, ``tpmstate0``, ``vga``, ``vmid``.

Индексные, от нуля включительно:

* ``scsi0`` … ``scsi30``
* ``net0`` … ``net31``
* ``virtio0`` … ``virtio15``
* ``sata0`` … ``sata5``
* ``ide0`` … ``ide3``
* ``ipconfig0`` … ``ipconfig15``

Значение — строка, число или bool. Bool уходит на PVE как ``0`` или
``1``. Пустая строка, длина больше 4096 и управляющие символы
отклоняются.

Не пересылаются, даже если их положить в ``params``:

* ``hostpci``, ``archive``, ``args`` и любой ключ вне списка;
* значение, содержащее ``/dev/`` или ``hostpci``;
* у дискового ключа значение, которое начинается с ``/`` или содержит
  ``..``.

Восстановление из архива и проброс устройства хоста этим методом
недоступны.

``POST /clone``
---------------

Клонирует гостя: ``POST /nodes/{node}/qemu/{vmid}/clone``.

Защищённый метод. Нужны ``Resource.Create`` на remote,
``Resource.Audit`` на исходного гостя и ``CSRFPreventionToken``.

.. code-block:: json

   {
     "remote": "nl-nl1-srv-pve-08",
     "node": "pve1",
     "vmid": 100,
     "auto_vmid": true,
     "params": {
       "name": "web-copy",
       "full": 1,
       "storage": "local-lvm"
     }
   }

* ``vmid`` — id источника, от ``100``.
* ``auto_vmid`` — если ``true`` и в ``params`` нет ``newid``, новым id
  становится следующий свободный.
* ``params`` — только ключи клонирования: ``description``, ``format``,
  ``full``, ``name``, ``newid``, ``snapname``, ``storage``, ``target``.

Ответ такой же, как у ``POST /create``: ``remote``, ``node``, ``vmid``
(это уже новый id) и ``upid``.

``POST /start``
---------------

Запускает уже созданного гостя:
``POST /nodes/{node}/qemu/{vmid}/status/start``.

Защищённый метод. Нужна ``Resource.PowerManagement`` на
``/resource/{remote}/guest/{vmid}``, даже если гость ещё не попал в кэш
PDM. Привилегия на другой VMID не подходит. Привилегия на весь remote
подходит.

.. code-block:: json

   {
     "remote": "nl-nl1-srv-pve-08",
     "node": "pve1",
     "vmid": 151
   }

Ответ: ``remote``, ``node``, ``vmid``, ``upid``.

Пример создания
---------------

.. code-block:: bash

   curl --cookie 'PDMAuthCookie=<ticket>' \
     --header 'CSRFPreventionToken: <token>' \
     --header 'Content-Type: application/json' \
     --data '{"remote":"nl-nl1-srv-pve-08","node":"pve1","auto_vmid":true,"params":{"name":"web","memory":2048,"cores":2}}' \
     'https://<pdm>:8443/api2/json/ext/create_vm/create'
