# Imprint

Lenguaje para declarar servidores. Un archivo `.imp` dice qué datos hay, qué rutas existen y quién puede usarlas; el compilador lo comprueba y genera un servidor en Rust con PostgreSQL.

También calcula qué lee, qué escribe y a qué otras rutas afecta cada una: su huella.

Es la versión 0.1: el lenguaje todavía cambia.

## Filosofía

- **Se declara qué, no cómo.** El programa dice qué datos hay y qué hace cada ruta; el SQL, las sesiones y las transacciones los pone el compilador.
- **Los permisos están a la vista.** Cada ruta dice quién puede usarla: `public`, `by User` o `by note.author`.
- **Los errores salen antes de arrancar.** Lo que el compilador puede comprobar no espera a que falle una petición.
- **Se sabe qué toca cada cambio.** La huella sale del mismo paso que genera el código, así que no se queda anticuada.
- **La base no cambia sola.** Si cambian los datos declarados, primero ves el plan y luego lo aplicas.

## Cuándo usarlo

Encaja en API JSON con cuentas, permisos y datos relacionados: tareas, blogs, tiendas pequeñas o el servidor de una app móvil.

No encaja si necesitas:

- Páginas web: Imprint solo genera la API.
- Decimales o paquetes de otros: todavía no los hay.
- Una base que no sea PostgreSQL.
- Un lenguaje estable: en la 0.1 puede cambiar la sintaxis.

## Qué necesitas

- [Rust](https://rustup.rs) 1.94 o más nuevo (`cargo --version`).
- PostgreSQL en marcha (`pg_isready`).
- [Node.js](https://nodejs.org), solo para descargar Imprint con `npx degit`.

## Instalar Imprint

Se hace una sola vez:

```bash
npx degit marioacalderon16-dev/imprint ~/imprint
```

```bash
cargo install --locked --path ~/imprint
```

No borres `~/imprint`: los servidores que generas usan su carpeta `runtime/`. Si la terminal no encuentra el comando `imprint`, añade `~/.cargo/bin` al `PATH`:

```bash
export PATH="$HOME/.cargo/bin:$PATH"
```

Para actualizarlo, repite los dos comandos con `npx degit --force` en el primero.

## Empezar un proyecto

### 1. Crea el proyecto

```bash
mkdir mi-proyecto
```

```bash
cd mi-proyecto
```

Guarda esto como `app.imp`. Son notas privadas, con cuentas y sesiones:

```imprint
data User {
  name: Text(2..40) unique
  password: Secret(10..200)
}

data Note {
  author: User
  text: Text(1..500)
}

post /signup(name, password) public -> User
  add User(name, password)

post /login(name, password) public -> Token
  login User(name, password)

post /notes(text) by User -> Note
  add Note(author: me, text)

get /notes(page) by User -> [Note]
  Note where author == me, newest first, 20 per page

delete /notes/{note} by note.author
  remove note
```

Los parámetros no llevan tipo porque lo toman del campo del mismo nombre, con sus límites.

Si usas git, añade `.imprint/` a tu `.gitignore`: es la carpeta de lo generado.

### 2. Compruébalo

```bash
imprint check app.imp
```

```
5 routes, no mistakes found
```

### 3. Arráncalo

```bash
createdb mi_proyecto
```

```bash
export DATABASE_URL=postgres://localhost/mi_proyecto
```

Si tu PostgreSQL pide usuario y contraseña: `postgres://usuario:clave@localhost/mi_proyecto`.

```bash
imprint run app.imp
```

```
listening on http://127.0.0.1:8080
```

La primera vez tarda más, porque compila las dependencias. Al arrancar crea las tablas. Si el puerto 8080 está ocupado, elige otro con `PORT`.

### 4. Pruébalo

En otra terminal, crea una cuenta:

```bash
curl localhost:8080/signup -d '{"name": "ana", "password": "correct horse"}'
```

```json
{"created":"2026-12-24T14:52:56.784101Z","id":1,"name":"ana"}
```

La contraseña se guarda cifrada y nunca aparece en una respuesta. Inicia sesión:

```bash
curl localhost:8080/login -d '{"name": "ana", "password": "correct horse"}'
```

```json
{"token":"fe2d8cd4..."}
```

Guarda el token que recibas y crea una nota:

```bash
TOKEN=pega-aquí-el-token
```

```bash
curl localhost:8080/notes -H "Authorization: Bearer $TOKEN" -d '{"text": "first"}'
```

```json
{"author":1,"created":"2026-12-24T14:52:57.727047Z","id":1,"text":"first"}
```

Pide tus notas:

```bash
curl localhost:8080/notes -H "Authorization: Bearer $TOKEN"
```

```json
[{"author":1,"created":"2026-12-24T14:52:57.727047Z","id":1,"text":"first"}]
```

Lo que el programa no permite se rechaza sin escribir nada más. Sin token, la respuesta es un 401. Con un texto vacío, un 422:

```json
{"error":"invalid","fields":{"text":"must have between 1 and 500 characters"},"message":"some fields are not valid"}
```

### 5. Cambia los datos

Añade un campo a `Note` en `app.imp`:

```
data Note {
  author: User
  text: Text(1..500)
  pinned: Bool = false
}
```

La base nunca cambia sola: con este programa, el servidor se niega a arrancar hasta que se migre. Mira primero el plan, en una terminal con `DATABASE_URL`:

```bash
imprint migrate app.imp
```

```
  ok   add Note.pinned

nothing was changed yet: --apply does it
```

Y aplícalo:

```bash
imprint migrate app.imp --apply
```

Para el servidor con Ctrl+C y arráncalo otra vez con `run`. La nota que ya existía tiene ahora `"pinned":false`.

### 6. Mira la huella

```bash
imprint trace app.imp
```

Entre otras rutas, muestra:

```
POST /notes  (by User)
  reads    User.id, sessions
  writes   Note
  affects  GET /notes
```

`affects` dice qué rutas de lectura pueden cambiar su respuesta después de esta.

### 7. Hazlo todo desde la consola

```bash
imprint console app.imp
```

Arranca el servidor y lo reinicia cada vez que guardas `app.imp`. Si hay un error, lo muestra y deja en marcha la versión anterior. Si cambian los datos, muestra el plan de migración. Las rutas se llaman sin `curl`, y `login` inicia la sesión:

```
public> post /login name=ana password="correct horse"
200 OK
{
  "token": "fe2d8cd4..."
}
signed in as ana
ana> post /notes text="second"
```

`help` muestra lo demás y `quit` para el servidor y sale.

Lo mismo en una ventana, con un formulario para cada ruta:

```bash
imprint window app.imp
```

"Check" busca errores. "Database" muestra las tablas y sus registros, sin poder cambiarlos y sin enseñar los `Secret`. También permite vaciar la base o eliminarla entera, y para eso pide escribir su nombre.

La ventana se instala aparte, porque tarda más en compilar:

```bash
cargo install --locked --features window --path ~/imprint
```

## Comandos

| Comando | Qué hace |
| --- | --- |
| `imprint check app.imp` | busca errores |
| `imprint trace app.imp` | muestra la huella de cada ruta |
| `imprint describe app.imp --json` | escribe el programa y su huella en JSON, para otras herramientas |
| `imprint run app.imp` | compila y arranca el servidor |
| `imprint console app.imp` | lo arranca, lo reinicia al guardar cambios y permite llamar a sus rutas |
| `imprint window app.imp` | lo mismo que `console`, en una ventana |
| `imprint build app.imp` | compila el servidor optimizado, listo para desplegar, y dice dónde está |
| `imprint migrate app.imp` | muestra cómo cambiaría la base; con `--apply`, la cambia |

El servidor se configura con variables de entorno: `DATABASE_URL` (obligatoria), `HOST`, `PORT` y, por cada servicio externo, `<SERVICIO>_URL` y `<SERVICIO>_TOKEN`.

## Probar el compilador

Desde `~/imprint`:

```bash
cargo test --workspace
```

## Para seguir

[SPEC.md](SPEC.md): el lenguaje completo, con las llamadas a servicios, las migraciones y lo que todavía no hay.

## Licencia

[MIT](LICENSE).
