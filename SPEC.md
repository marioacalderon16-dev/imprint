# Especificación de Imprint

Describe el lenguaje tal como lo acepta el compilador de la versión 0.1.
Si este documento y el compilador no coinciden, uno de los dos tiene un error.

Un programa Imprint es un archivo `.imp` que declara datos, servicios y rutas.
El compilador lo comprueba, calcula qué toca cada ruta y genera un servidor en Rust con PostgreSQL.

Los bloques `imprint` de este documento se compilan en las pruebas:

- Un bloque que contiene `# error:` debe rechazarse con ese mensaje. Los demás deben aceptarse.
- Un bloque sin ningún `data` usa los datos y servicios de este programa:

```imprint
data User {
  name: Text(1..40) unique
  email: Text(3..200) private
  password: Secret(10..200)
  admin: Bool = false
}

data Post {
  author: User
  title: Text(1..120)
  body: Text(1..5000)
  state: Choice(draft, live) = "draft"
  note: Text?
  visits: Int(0..1000000) = 0
  due: Time?
}

data Comment {
  post: Post cascade
  author: User
  body: Text(1..2000)
  unique (post, author)
}

service mail {
  send(to: Text, text: Text)
  verify(address: Text) -> (code: Text(1..20), detail: Text?)
}
```

## 1. Texto del programa

- `#` empieza un comentario que llega hasta el final de la línea.
- Los bloques se marcan con sangría de espacios. Los tabuladores no se aceptan.
- Dentro de `( )`, `[ ]` y `{ }` se puede cambiar de línea con libertad.
- Los nombres llevan letras sin tilde, dígitos y `_`. Los de datos empiezan por mayúscula; los de campos, servicios, acciones, parámetros y variables, no.
- Los textos van entre comillas dobles y admiten `\n`, `\"` y `\\`.
- Los números son enteros de 64 bits. `-3` es un número negativo, pero no hay negación de una expresión: se escribe `0 - x`.
- En los datos, los servicios y los parámetros, la coma entre elementos es opcional si ya los separa una línea o un espacio.

Un archivo contiene, en cualquier orden, declaraciones `data`, `service` y rutas.

**Varios archivos.** Antes de sus declaraciones, un archivo puede decir qué otros forman parte del programa, uno por línea:

```
use "users.imp"
use "orders/checkout.imp"
```

- La ruta se escribe con `/` y parte de la carpeta del archivo que contiene el `use`. Puede subir con `../`, pero no empezar por `/`. De un enlace simbólico cuenta la carpeta del archivo al que lleva.
- Un archivo usado puede usar otros. Cada uno se lee una sola vez, aunque lo usen varios o se usen entre sí.
- Los datos, servicios y rutas de todos se ven entre sí, así que no se pueden repetir en dos archivos.
- Pasar una declaración de un archivo a otro no cambia la base ni las llamadas pendientes.

## 2. Tipos

| Tipo | Valores | Límites si no se indican |
|---|---|---|
| `Text(a..b)` | Texto de `a` a `b` caracteres | `0..10000` |
| `Int(a..b)` | Entero entre `a` y `b` | Todo el rango de 64 bits |
| `Bool` | `true` o `false` | |
| `Time` | Instante en UTC; en JSON, RFC 3339 | |
| `Choice(x, y)` | Una de las opciones; se escribe como texto: `"x"` | |
| `Secret(a..b)` | Contraseña de `a` a `b` caracteres | `8..200` |
| `Dato` | Referencia a un registro de ese dato | |
| `Dato.campo` | El mismo tipo que ese campo | |

- `?` después del tipo de un campo indica que puede faltar. Su valor es entonces `none`.
- `Dato.campo` toma el tipo y sus límites, pero no el `?` ni los modificadores. No puede apuntar a otro campo que a su vez tome prestado su tipo.
- `Token` solo existe como respuesta de una ruta que inicia sesión.

### Secret

Un `Secret` recibido solo se puede guardar o usar en `login`. Al guardarlo se cifra con Argon2.
Un `Secret` guardado solo sirve para que `login` lo compruebe: no se puede leer, copiar, enviar ni comparar.
Lo único que se puede preguntar de un `Secret?` es si es `none`.

El límite de quien lo recibe debe caber en el del campo, porque después de cifrarlo ya no se puede comprobar:

```imprint
post /password(password: Secret(1..10)) by User
  change me(password)
# error: 10..200 are needed here
```

```imprint
post /copy/{user} by User
  change user(password: me.password)
# error: a saved Secret cannot be read, sent or copied
```

## 3. Datos

```
data Nombre [was Anterior] {
  campo: Tipo[?] [= valor] [unique] [private] [cascade] [was anterior | from cálculo]
  unique (campo, campo)
  condicion when expresión
}
```

Todo registro tiene además `id` (`Int`) y `created` (`Time`). Los pone Imprint: se pueden leer, pero no escribir.

| Modificador | Efecto |
|---|---|
| `= valor` | Valor si no se da otro. Es un literal, `now` o `now` más o menos una sola duración de hasta 365000 días, y debe caber en el tipo |
| `unique` | Dos registros no pueden tener el mismo valor. No se permite en `Secret` |
| `private` | El campo no aparece cuando se responde con el registro |
| `cascade` | Al borrar el registro al que apunta, este se borra también. Solo en referencias |
| `was nombre` | Cómo se llamaba antes (sección 15) |
| `from cálculo` | Qué tendrán los registros que ya existen cuando se añada el campo (sección 15) |

- `unique (a, b)` impide que se repita la combinación. Los campos no se repiten, y la misma restricción no se declara dos veces.
- Sin `cascade`, no se puede borrar un registro mientras otro apunte a él.
- `private` protege el registro, no el valor: una ruta puede responder `user.email` si lo pide de forma expresa.
- Los nombres de datos no se pueden repetir, ni siquiera cambiando mayúsculas, y hay algunos reservados, como los de los tipos. Tampoco pueden terminar en `_pkey`, `_seq` o `_idx`, que usa la base.
- Un campo no puede llamarse `me`, que siempre es quien pregunta. Si ya existe, se renombra: `owner: User was me`. Tampoco `tableoid`, `xmin`, `xmax`, `cmin`, `cmax` ni `ctid`, que usa la base.
- Una condición no puede llamarse como un campo del mismo dato, ni como otra condición suya, ni `was` o `from`.
- Un `unique` no admite textos de más de unos 2600 bytes entre todos sus campos: al guardarlos, la ruta puede responder 422.

### Condiciones

`condicion when expresión` da nombre a algo que dicen los campos de un registro. Se usa como un `Bool` suyo en las rutas y en un `where`:

```imprint
data Withdrawal {
  amount: Int(1..1000000)
  status: Choice(requested, paid, rejected) = "requested"
  receipt: Text(4..80)?
  due: Time?

  pending when status == "requested"
  payable when pending and receipt != none
  late when due != none and due < now
}

service bank {
  transfer(amount: Int) -> (receipt: Text(4..80))
}

get /late(page) public -> [Withdrawal]
  Withdrawal where late and not payable, newest first, 20 per page

post /withdrawals/{withdrawal}/pay public
  need withdrawal.payable else conflict "it cannot be paid"
  later bank.transfer(amount: withdrawal.amount) as reply
    if withdrawal.pending
      change withdrawal(status: "paid", receipt: reply.receipt)
  else
    if withdrawal.pending
      change withdrawal(status: "rejected")

get /withdrawals/{withdrawal}/receipt public -> Text
  need withdrawal.payable else missing
  withdrawal.receipt
```

- Una condición define, no protege: nada impide guardar un registro que no la cumple. Para exigirla se escribe `need`.
- Mientras se espera la respuesta de un `later`, el registro puede cambiar. Por eso el ejemplo vuelve a mirar `pending`: sin ese `if`, pisaría lo que otra ruta haya hecho. Si el servicio ya actuó y la condición no se cumple, el programa decide qué hacer.
- Compara los campos de su propio registro entre sí, con valores escritos o con `now`, y puede usar otras condiciones del mismo dato si no se necesitan en círculo. No calcula, no sigue referencias y no hace consultas; `.length` de un `Text` sí se admite. Con las condiciones que usa, no puede pasar de 400 valores y campos.
- Lo que comprueba cuenta como comprobado (sección 7): después de `need withdrawal.payable`, `withdrawal.receipt` es un valor seguro.
- Se llega a ella a través de una referencia: `line.withdrawal.payable`. En un `where`, si la referencia está vacía da `false`, y su `not` da `true`.
- No es un campo: no se guarda ni aparece en las respuestas, no se puede cambiar, no ordena ni sirve en `unique` o `from`. Añadirla, cambiarla o quitarla no necesita migrar.
- La huella cuenta los campos que mira.
- Entre textos, `<`, `>` y `has` siguen en un `where` las reglas de la base, que pueden no ordenar las letras igual que una ruta.

```imprint
data Withdrawal {
  receipt: Text?
  payable when receipt != none
}

post /withdrawals/{withdrawal} public
  change withdrawal(payable: true)
# error: payable is a condition of Withdrawal, not a field
```

```imprint
data Withdrawal {
  cents: Int
  big when cents / 100 > 1000
}
# error: a condition compares, but does not calculate
```

## 4. Servicios

Un servicio es un programa externo al que se llama por HTTP con `later` (sección 9).

```
service nombre {
  accion(parametro: Tipo, ...) [-> (campo: Tipo, ...)]
}
```

Lo que sigue a `->` es la respuesta que se espera. Ni los parámetros ni la respuesta pueden contener un `Secret`.

## 5. Rutas

```
metodo /camino[(parametros)] public|by quien [-> respuesta]
  cuerpo
```

El método es `get`, `post`, `patch` o `delete`. Un `get` no puede cambiar nada ni llamar a servicios.

### Camino

Cada parte es texto fijo o `{dato}`: el nombre de un dato empezando por minúscula. La petición lleva ahí un `id`, y dentro de la ruta ese nombre es el registro. Si no existe, se responde 404.
El mismo dato no puede aparecer dos veces en un camino, y `{me}` no se permite.

### Parámetros

```
nombre[?][: Tipo] [= valor]
```

- En `get` y `delete` llegan en la dirección (`?a=1`); en `post` y `patch`, en un cuerpo JSON.
- Si no se escribe el tipo, se toma del campo del mismo nombre. Se busca primero en el dato que responde la ruta y después en los que usa el cuerpo con `add`, `login` o `change` sobre un registro del camino.
- `?` indica que puede faltar; con `= valor` se usa ese valor si falta. Si se envía una referencia opcional, el registro tiene que existir.
- Un parámetro que es una referencia llega como `id` y se convierte en el registro, o en `none` si es opcional y no se envía.
- `page`, sin tipo, es especial: vale 1 si falta, llega hasta 1000000 y sirve para paginar. Con tipo, debe ser un `Int` dentro de esos límites, como `page: Int(1..50) = 1`.
- Un parámetro que la ruta no declara se rechaza con 422. También `null`: para omitir un parámetro opcional, no se envía.

### Quién

Toda ruta dice quién puede usarla:

| Forma | Quién puede |
|---|---|
| `public` | Cualquiera |
| `by User` | Quien haya iniciado sesión como `User` |
| `by post.author` | Quien haya iniciado sesión y sea esa persona |

En una ruta con `by`, `me` es el registro de quien pregunta. Ningún otro nombre puede llamarse `me`.
`by` solo puede usar lo que hay en el camino, porque se decide antes de leer los parámetros:

```imprint
get /mine(user: User) by user -> User
  user
# error: `by` is settled before the input is read
```

El orden es siempre identidad, registros del camino, permiso y, por último, parámetros. Así, quien no tiene permiso no averigua qué acepta la ruta.

### Respuesta

| Forma | JSON |
|---|---|
| Sin `->` | Ninguno; estado 204 |
| `-> Post` | El registro: `id`, `created` y los campos que no son `private` ni `Secret` |
| `-> [Post]` | Una lista de registros. Debe estar paginada |
| `-> Post with author` | El registro, con el autor completo en lugar de su `id` |
| `-> [Post with author]` | Lo mismo en una lista |
| `-> Int`, `Text`, `Bool`, `Time` | `{"value": ...}` |
| `-> Token` | `{"token": ...}` |

El valor de la última línea del cuerpo es la respuesta y debe ser de ese tipo.
El estado es 201 si un `post` responde con un registro que acaba de crear con `add`, y 200 en los demás casos.
`with` admite varios campos separados por comas. Deben ser referencias y no ser `private`.

```imprint
get /posts(page) public -> [Post with author]
  Post where state == "live", newest first, 20 per page

post /posts(title, body, note?) by User -> Post
  add Post(author: me, title, body, note)

patch /posts/{post}(title?, body?) by post.author -> Post
  change post

delete /posts/{post} by post.author
  remove post
```

## 6. Instrucciones

| Instrucción | Efecto |
|---|---|
| `nombre = valor` | Da nombre a un valor |
| `need condicion else motivo` | Si no se cumple, la ruta termina y responde el motivo |
| `add Dato(...)` | Crea un registro. Es también un valor: el registro creado |
| `change registro(...)` | Cambia un registro. Es también un valor: el registro cambiado |
| `remove registro` | Borra un registro |
| `remove Dato where ...` | Borra todos los que cumplen la condición, que es obligatoria |
| `for x in lista` | Repite el bloque con cada registro |
| `if condicion` / `else` | Elige un bloque. `else` es opcional. No es un valor |
| `later servicio.accion(...)` | Llama a un servicio después (sección 9) |
| `logout` | Cierra la sesión con la que se hizo la petición. Solo en rutas con `by` |

Si algo falla, no queda hecho nada de lo que la ruta había cambiado.

**Nombres.** Un nombre dado con `=` se puede volver a dar si el tipo es el mismo; los parámetros, los registros del camino y las variables de `for`, no. Un nombre creado dentro de un bloque no existe fuera de él. Dar nombre a una referencia carga su registro: `autor = post.author`. Si es opcional y está vacía, el nombre vale `none`.

**Motivos.** Son `missing` (404), `conflict "mensaje"` (409) y `forbidden "mensaje"` (403). El mensaje de `missing` es opcional.

**Argumentos.** Se escriben `campo: valor`. `campo` solo equivale a `campo: campo`. Ninguno se puede repetir.

**`add`** exige todos los campos que no son opcionales ni tienen valor por defecto. Si recibe un parámetro opcional que ha faltado, usa el valor por defecto del campo; `none` escrito deja vacío un campo opcional.

**`change`** necesita el nombre de un registro, no una expresión. Sin argumentos, aplica todos los parámetros de la ruta que se llaman como un campo. Si un parámetro opcional ha faltado, el campo conserva su valor; para vaciarlo se escribe `none`.

Un valor que se calcula y no se usa es un error:

```imprint
post /visit/{post} public
  post.visits + 1
# error: this value is computed and then ignored
```

```imprint
post /visit/{post} public -> Int
  total = post.visits + 1
  need total < 1000 else conflict "too many visits"
  if post.state == "live"
    change post(visits: total)
  else
    total = 0
  total
```

## 7. Expresiones

De menor a mayor prioridad:

| Operadores | Sobre | Da |
|---|---|---|
| `or` | `Bool` | `Bool` |
| `and` | `Bool` | `Bool` |
| `not` | `Bool` | `Bool` |
| `==` `!=` | Dos valores del mismo tipo | `Bool` |
| `<` `<=` `>` `>=` | `Int`, `Time` o `Text` | `Bool` |
| `has` | `Text` dentro de `Text`, sin distinguir mayúsculas; en un `where`, las que conozca la configuración regional de la base | `Bool` |
| `+` `-` | `Int`, o una duración sobre un `Time`; `+` también une textos | `Int`, `Time` o `Text` |
| `*` | `Int`, o una duración por un `Int` | `Int` o duración |
| `/` `%` | `Int`; tienen la misma prioridad que `*` | `Int` |

- Las comparaciones no se encadenan: `1 < x and x < 3`.
- `/` descarta los decimales y `%` da el resto: `-7 / 2` es `-3` y `-7 % 2` es `-1`. Dividir entre un `0` escrito es un error; si el cero aparece al ejecutar, la ruta responde 422.
- Si una operación no cabe en 64 bits, la ruta responde 422.
- También son valores los literales, `none`, `now`, los nombres, `registro.campo`, `add`, `change`, `login` y las consultas.
- `registro.campo.campo` sigue referencias y carga cada registro.

**Textos.** `+` une dos valores si al menos uno es un `Text`. El otro puede ser `Text`, `Int` o `Choice`. `.length` da cuántos caracteres tiene un `Text`:

```imprint
get /posts/{post}/line public -> Text
  need post.title.length > 3 else missing
  post.title + " (" + post.state + "), " + post.visits / 1000 + " thousand visits"
```

- Se une de izquierda a derecha: `1 + 2 + " posts"` es `"3 posts"`.
- Un texto unido no puede pasar de 1 MB. Si no cabe en el campo donde se guarda, la ruta responde 422.

**Tiempos.** Una duración es un número seguido de `seconds`, `minutes`, `hours` o `days`, también en singular. Se suma o se resta a un `Time`, se suma o se resta a otra duración y se multiplica por un `Int`:

```imprint
data Plan {
  days: Int(1..365)
}

data Pass {
  plan: Plan
  ends: Time
  expires: Time = now + 7 days
}

post /passes(plan) public -> Pass
  add Pass(plan, ends: now + plan.days * 1 day + 12 hours)

get /passes/recent public -> Int
  count Pass where created > now - 7 days and ends > now
```

- `1 day` son siempre 24 horas, y todo está en UTC. No hay meses ni años.
- Una duración puede tener nombre, pero no se guarda en un dato, no se recibe, no se responde ni se compara.
- Dos tiempos no se restan: `now - post.created > 1 hour` se escribe `post.created < now - 1 hour`.
- Un `Time` llega hasta el microsegundo, como en la base; lo que sobra se descarta.
- Un `Time` está entre los años 0 y 9999 en UTC. Si uno que llega o un resultado cae fuera, la ruta responde 422.
- `now` vale lo mismo en toda la ruta, también en los valores por defecto. Lo que sigue a la respuesta de un `later` tiene el suyo: el momento en que se ejecuta. `created` lo pone la base con su propio reloj, y también los campos que una versión anterior en marcha no conoce.

**Opcionales.** Un valor que puede faltar no se acepta donde hace falta uno seguro, ni tiene campos ni orden. Se puede comparar con `==` y `!=`, también con `none`. Comparar con `none` algo que nunca falta es un error.

Después de comprobar que no es `none`, se puede usar como un valor seguro:

```imprint
post /notify/{post} public
  if post.note != none
    later mail.send(to: post.author.email, text: post.note)

get /posts/{post}/late public -> Bool
  need post.due != none else missing "it has no date"
  post.due < now
```

```imprint
post /notify/{post} public
  later mail.send(to: post.author.email, text: post.note)
# error: this may be none, and Text is needed here
```

- Vale dentro de `if x != none`, en el `else` de `if x == none`, después de `need x != none` y en el resto de un `x != none and ...` o un `x == none or ...`.
- Vale para variables, parámetros, campos de la respuesta de un servicio y campos de un registro que ya tiene nombre: `post.note`. No vale a través de una referencia, `post.author.note`, porque cada lectura vuelve a la base: antes se le da nombre, `author = post.author`, y se comprueba `author.note`.
- Deja de valer al cambiar el registro o dar otro valor a la variable. En un bucle, eso cuenta desde la primera vuelta.
- No pasa a lo que sigue a la respuesta de un `later`: allí se comprueba otra vez.
- Comprobada una referencia opcional que tiene nombre, es un registro como los demás: se puede cambiar y borrar.
- Dentro de un `where`, solo cuenta lo comprobado antes de la consulta.

## 8. Consultas

```
Dato [where condicion] [, campo first] [, newest first | , oldest first] [, N per page]
one Dato [where condicion] [, campo first] [, newest first | , oldest first] else motivo
count Dato [where condicion]
any Dato [where condicion]
```

| Forma | Da |
|---|---|
| `Dato ...` | Una lista |
| `one Dato ...` | El primer registro, o termina con el motivo si no hay |
| `count Dato ...` | Cuántos hay |
| `any Dato ...` | Si hay alguno |

- `campo first`, `newest first` u `oldest first`, y el tamaño de página se dan una sola vez cada uno, en cualquier orden.
- El orden es el de creación, de más antiguo a más nuevo si no se dice otra cosa. Lo da el `id`: entre registros creados a la vez, `created` puede no coincidir.
- `count` y `any` no tienen orden ni páginas. Dentro de un `where`, lo que va detrás de ellos es de la consulta que se filtra: en `one Post where any Comment, newest first else missing`, ordena `Post`.
- `campo first` pone delante los registros con ese campo en `true`. Dentro de cada grupo sigue el orden de creación, se escriba antes o después.
- `N per page`, con N de 1 a 1000, exige el parámetro `page`. Una ruta solo puede responder con una lista paginada; `for` admite listas completas.

**`where`.** Un nombre es un campo del dato consultado o un nombre de la ruta. Si podría ser los dos, el campo se escribe con punto: `.post == post`. Hay que hacerlo con cada nombre que se repita, y entonces ese nombre sin punto es el de la ruta. Si solo hace falta el de la ruta, se le da antes otro nombre: `texto = body`.

```imprint
get /posts/{post}/comments(page) public -> [Comment]
  Comment where post == post, 50 per page
# error: write the field as .post
```

```imprint
get /posts/{post}/comments(page) public -> [Comment with author]
  need post.state == "live" else missing
  Comment where .post == post, oldest first, 50 per page

get /posts/{post}/latest public -> Comment
  one Comment where .post == post, newest first else missing "no comments yet"

get /pending by User -> Int
  count Post where author == me and (due == none or note != none)

get /search(text: Text(1..80), page) public -> [Post]
  Post where title has text and not state == "draft", 20 per page
```

**Un campo primero.** Sirve para lo fijado, lo urgente o lo destacado:

```imprint
get /people(page) public -> [User]
  User, admin first, newest first, 20 per page
```

- Solo puede ser un campo, de tipo `Bool` y sin `?`, del dato consultado. No se siguen referencias.
- Siempre es un campo, aunque la ruta tenga un nombre igual: no se escribe con punto.
- `newest first` y `oldest first` son siempre el orden de creación. Un campo llamado `newest` u `oldest` no se puede poner primero.

```imprint
get /people(page) public -> [User]
  User, name first, 20 per page
# error: only a Bool can go first
```

**Valores que faltan.** Un campo opcional se puede comparar con otro que no lo es. Con `==` y `!=`, `none` es distinto de cualquier valor. Con `<`, `<=`, `>`, `>=` y `has`, si falta alguno, sea un campo o un valor de la ruta, la comparación da `false`, y su `not` da `true`:

```imprint
# Those without a date are also here.
get /on-time public -> Int
  count Post where not due < created

get /by-author(author?: User, page) public -> [Post]
  Post where author == none or .author == author, 20 per page
```

**Cálculos.** Se puede calcular con los campos, como en una ruta:

```imprint
get /busy(page) public -> [Post]
  Post where visits / 10 > title.length and due + 1 day > now, 20 per page

get /signed public -> Int
  count Comment where body has "by " + author.name
```

- Un registro no puede hacer fallar la consulta: sus cálculos no tienen límite de tamaño. Si falta un valor, o se divide entre un campo que vale cero, el resultado es `none`, y se compara como un campo que falta.
- Lo que solo usa valores de la ruta se calcula antes, y responde 422 si no cabe o divide entre cero. Si falta un parámetro opcional, también da `none`: `count Post where visits > least + 1` no cuenta nada sin `least`. Fuera de un `where` hay que comprobarlo antes.
- La base calcula registro a registro. En datos con muchos registros conviene filtrar además por una referencia.

**Referencias.** Desde un campo se pueden seguir referencias, una o varias, en cualquier consulta con `where` y en `remove`:

```imprint
get /received(page) by User -> [Comment with author]
  Comment where post.author == me and not author == me, newest first, 50 per page

post /posts/{post}/clean by post.author
  remove Comment where .post == post and .post.author.admin == false
```

Si se sigue una referencia opcional que está vacía, no hay nada que comparar: la comparación da `false`, también con `!=` y con `none`, y su `not` da `true`. La propia referencia sí se compara con `none`: con `editor: User?`, `editor == none` da los que no tienen editor, `editor.name != "ana"` exige que haya editor; `not editor.name == "ana"`, no.

## 9. Llamadas a servicios

`later` apunta la llamada en la misma transacción que los cambios: o quedan los dos o ninguno. Se envía después, cuando la ruta ya ha respondido.

### Protocolo

La llamada es `POST <SERVICIO>_URL/<accion>` con los argumentos en JSON, la cabecera `Idempotency-Key` y, si existe `<SERVICIO>_TOKEN`, `Authorization: Bearer`. El servicio dispone de 20 segundos.

| Responde | Significa |
|---|---|
| 200 a 299 | Aceptado |
| 402 o 422 | Rechazado |
| Otra cosa, o nada | No se sabe: se vuelve a preguntar con la misma clave, cada vez más espaciado hasta una hora |

El servicio debe reconocer la clave y no hacer dos veces lo mismo, porque una llamada puede llegar repetida.
Sin `<SERVICIO>_URL`, las llamadas se guardan y esperan.

### Sin esperar respuesta

`later` sin `as` se abandona después de 12 intentos. Un rechazo cuenta como un intento fallido, y también una respuesta que no tiene lo que la acción declara.

### Esperando respuesta

Con `as` se dice qué hacer con la respuesta. El `else` es obligatorio y se ejecuta si el servicio rechaza. La acción debe declarar una respuesta.

```imprint
post /posts/{post}/publish by post.author -> Post
  need post.state == "draft" else conflict "already published"
  later mail.verify(address: me.email) as reply
    change post(state: "live", note: reply.code)
  else
    change post(note: "the address was refused")
  post
```

- Solo se ejecuta uno de los dos bloques, y sus efectos ocurren una sola vez.
- Puede pasar mucho tiempo, así que los registros se vuelven a leer. Los demás valores se guardan como estaban, también el `page` que usa `N per page`.
- No se pueden conservar un `Secret`, un `Token`, una lista ni otra respuesta.
- Nadie espera el resultado: no se permiten `need`, `one` ni `logout`. Se usa `if`.
- La respuesta solo se usa campo a campo y solo en el primer bloque.
- Si la acción declara campos, la respuesta debe ser un objeto JSON que los tenga. Puede traer otros, que se ignoran. Si no es válida, cuenta como «no se sabe».
- Los reintentos no tienen límite.

```imprint
post /check/{post} public
  later mail.verify(address: "a@example.com") as reply
    need post.state == "draft" else missing
    change post(note: reply.code)
  else
    change post(note: none)
# error: nobody is waiting for an answer here
```

**Cambios de programa.** Cada continuación se reconoce por el código que genera. Si una versión nueva ya no la tiene, porque cambió o porque el compilador genera otro código, las llamadas pendientes esperan sin enviarse y el servidor lo avisa al arrancar. Continúan si vuelve la versión que las tenía.

Para actualizar sin dejar llamadas en espera:

1. Se arranca la versión nueva sobre la misma base sin parar la anterior. Cada una atiende solo las continuaciones que conoce.
2. Las peticiones pasan a la versión nueva.
3. Se anota la última llamada: `SELECT max(id) FROM imprint_outbox;`
4. Se para la anterior cuando no quede ninguna pendiente hasta ese número:
   `SELECT count(*) FROM imprint_outbox WHERE done IS NULL AND id <= ...;`

Si las declaraciones `data` han cambiado, antes hay que migrar, y solo sirve si los cambios admiten la versión anterior en marcha (sección 15).

## 10. Sesiones

`login Dato(clave, secreto)` recibe exactamente un campo `Text` con `unique` y uno `Secret`, ninguno opcional. Da un `Token`, o responde 401 sin decir cuál de los dos falló.

```imprint
post /signup(name, email, password) public -> User
  add User(name, email, password)

post /login(name, password) public -> Token
  login User(name, password)

post /logout by User
  logout
```

El token se envía como `Authorization: Bearer <token>`, dura 30 días y solo vale para el dato con el que se inició la sesión. En la base se guarda su resumen, no el token.

Al cambiar un `Secret` de un registro con `change` se cierran sus sesiones, menos la de quien hace la petición. En una ruta `public` o en lo que sigue a un servicio se cierran todas. Un parámetro opcional que no llega no cambia el secreto ni cierra nada.

Después de 10 intentos fallidos con la misma clave en 15 minutos, `login` responde 429 hasta que pasen, también con el secreto correcto. `Retry-After` dice cuántos segundos faltan. Da igual que la clave exista o no, y acertar pone la cuenta a cero.
Cada servidor lleva su propia cuenta en memoria. No limita a quien prueba muchas claves distintas: eso corresponde al proxy, que conoce la dirección de cada cliente.

Comprobar o guardar un `Secret` es lento a propósito. Las rutas que lo hacen pasan de pocas en pocas (4 como mucho, según los núcleos) y esperan su turno sin ocupar una conexión a la base, así que las demás rutas siguen respondiendo. Si el turno no llega en 5 segundos, responden 503 con `Retry-After`.

**Permisos olvidados.** `by User` deja entrar a cualquier `User`. `imprint check` avisa si una ruta así responde, cambia o borra un registro de su camino que es de alguien y no comprueba de quién:

```imprint
get /drafts/{post} by User -> Post
  post
```

- Es de alguien si uno de sus campos señala al dato de `me`, directamente o a través de otros (`line.order.buyer`). Una cuenta es de sí misma, pero leer la de otro no se avisa.
- Cuenta como comprobación `by post.author`, comparar el registro con `me`, preguntar algo de `me` (`need me.admin`) o buscar algo suyo (`need any Member where user == me and ...`). Vale en un `need`, un `if` o un `one`, también a través de un nombre.
- `!=` y `count` no cuentan en un `need`: `need user != me` no dice quién puede.
- Es solo un aviso: el programa sigue siendo válido, porque compartirlo puede ser lo que se quiere. Que no avise tampoco asegura que el permiso sea el correcto.
- No mira los registros que llegan como parámetros ni las listas, como `Comment where .post == post`.

## 11. Huella

`imprint trace` muestra qué toca cada ruta:

| Línea | Contenido |
|---|---|
| `reads` | Datos y campos que lee. Sin campo, el registro entero |
| `writes` | Datos y campos que escribe, incluidos los que se borran en cascada |
| `calls` | Acciones de servicios que llama |
| `affects` | Rutas de lectura cuya respuesta puede cambiar |
| `isolated` | `yes` si se ejecuta como si estuviera sola |

- La huella se registra al generar el código, así que no puede separarse de él.
- Las continuaciones aparecen como entradas propias: `POST /x > mail.verify answers`.
- Una ruta con `by` lee `sessions` y el `id` de quien pregunta. Iniciar o cerrar sesión no aparece en `affects`, porque afectaría a todas las rutas con `by`.

## 12. Concurrencia

- Un `get` con `by`, o con varias consultas, ve la base en un solo instante.
- Una ruta que cambia algo es una transacción. Los registros que cambia o borra quedan bloqueados desde que se leen.
- Si una decisión depende de datos que no están bloqueados, esa ruta y todas las que escriben esos datos se ejecutan aisladas (`SERIALIZABLE`). El compilador lo decide solo.
- Un choque entre transacciones se reintenta hasta 50 veces. Después se responde 503.
- Si dos peticiones bloquean los mismos registros en distinto orden, cada una espera a la otra hasta que PostgreSQL lo detecta (un segundo, si no se configura otra cosa) y una empieza de nuevo. Para que no pase, el compilador los bloquea juntos y por `id`, antes de leer el primero, en estos casos:
  - registros del mismo dato que llegan por la ruta, los parámetros o `me`, o que se nombran en líneas seguidas, aunque haya `need` entre ellas, pero no si hay un cambio;
  - lo que señalan los campos del registro de un `for`, como `product = line.product`, fuera de un `if` y si el `for` no ha cambiado antes ese campo;
  - un `for` que pide otro orden, como `newest first`, o que recorre una lista con nombre.
  Por eso una petición puede esperar por un registro que no llega a usar, si la rechaza un `need` o un `else` que está antes de su línea.
- Cuando no puede ordenarlos, `imprint check` da un aviso y el programa sigue siendo válido: un registro que depende de otro ya bloqueado del mismo dato, un `for` en otro orden cuyo `where` también cambia algo, o dos rutas, o dos ramas de un `if`, que bloquean dos datos en orden contrario. Bloquear antes nunca adelanta un error ni repite un cambio. Puede avisar de más: no compara las condiciones de dos `if` ni sabe si cada vuelta de un `for` busca el mismo registro. No avisa de los que se bloquean sin nombrarlos: al borrar con `remove ... where` o en cascada, o al guardar una referencia a ellos.

Por eso este límite se cumple aunque lleguen muchas peticiones a la vez:

```imprint
post /posts/{post}/comments(body) by User -> Comment
  need (count Comment where .post == post) < 100 else conflict "too many comments"
  add Comment(post, author: me, body)
```

## 13. Errores HTTP

El cuerpo es `{"error": codigo, "message": texto}`. En los errores de validación de los parámetros se añade `fields`, con un mensaje por campo.

| Estado | `error` | Cuándo |
|---|---|---|
| 400 | `malformed` | El cuerpo no es un objeto JSON |
| 401 | `unauthenticated` | Falta un token válido, o las credenciales no son correctas |
| 403 | `forbidden` | No es quien dice `by`, o lo dice un `need` |
| 404 | `missing` | No existe el registro, o lo dice un `need` o un `one` |
| 409 | `conflict` | Lo dice un `need`, se repite un `unique` o se borra algo que otro registro necesita |
| 422 | `invalid` | Un valor no es válido o está fuera de sus límites |
| 429 | `too_many` | Demasiados intentos fallidos de iniciar sesión |
| 503 | `busy` | Demasiados cambios a la vez, o demasiada gente iniciando sesión |
| 503 | `unavailable` | La base no responde. Solo en `GET /health` |
| 500 | `internal` | Fallo del servidor; el detalle solo aparece en su registro |

## 14. Herramienta y servidor

| Comando | Efecto |
|---|---|
| `imprint check <archivo>` | Busca errores y avisa de bloqueos sin orden y de permisos que quizá faltan |
| `imprint trace <archivo>` | Muestra la huella de cada ruta |
| `imprint describe <archivo> --json` | Escribe el programa y su huella en JSON, para otras herramientas |
| `imprint build <archivo>` | Genera el servidor en `.imprint/`, lo compila optimizado y dice dónde queda |
| `imprint run <archivo>` | Lo compila sin optimizar, que es más rápido, y lo arranca |
| `imprint console <archivo>` | Como `run`, pero vuelve a arrancarlo cuando cambian sus archivos y permite llamar a sus rutas |
| `imprint window <archivo>` | Lo mismo que `console` en una ventana, si se instaló con `--features window` |
| `imprint migrate <archivo>` | Muestra cómo cambiaría la base, o la cambia (sección 15) |

Con varios archivos se da el principal, el que usa a los demás: de él toma su nombre el servidor.

En `console`, un parámetro se escribe `nombre=valor` y se envía según su tipo; con `nombre:=valor`, el valor es JSON y va tal cual. Una ruta `-> Token` inicia sesión, y `as` cambia de una sesión a otra. La base solo cambia al escribir `migrate --apply`. `help` muestra todas las órdenes.

`window` muestra además lo que tiene la base, sin cambiarlo. Un `Secret` sale como `(secret)`. Vaciarla quita los registros del programa, sus sesiones y sus llamadas pendientes, y deja las tablas; eliminarla la quita entera, también lo que no sea del programa. Las dos piden escribir el nombre de la base y no se pueden deshacer.

El JSON de `describe` tiene:

| Clave | Contenido |
|---|---|
| `format` | Versión de este formato, ahora `1`. Sube si cambia de forma incompatible; puede ganar claves sin subir |
| `data` | Cada dato: sus campos, sus `unique` de varios campos y los nombres de sus condiciones |
| `services` | Cada servicio: sus acciones, con lo que reciben y responden |
| `routes` | Cada ruta: método, dirección, quién puede usarla, `ids` de la dirección, parámetros, respuesta y huella |

- Los tipos llegan resueltos y con sus límites: `{"is": "Int", "min": 0, "max": 9}`. Sin límite, no está la clave. Una referencia es `{"is": "Ref", "data": "User"}`.
- Un valor por defecto con `now` es `{"now": segundos}`, lo que se le suma.
- `returns` es `null` si no responde nada. En una lista, `perPage` es lo que cabe en cada página, si siempre es lo mismo.
- En `reads` y `writes`, `"*"` es el registro entero.
- `answers` tiene la huella de cada continuación de la ruta.

El servidor se configura con variables de entorno:

| Variable | Uso | Si falta |
|---|---|---|
| `DATABASE_URL` | Base PostgreSQL | No arranca |
| `HOST` | Dirección donde escucha | `127.0.0.1` |
| `PORT` | Puerto | `8080` |
| `<SERVICIO>_URL` | Dirección del servicio | Las llamadas esperan |
| `<SERVICIO>_TOKEN` | Credencial para el servicio | No se envía |

La conexión a la base se cifra según el `sslmode` de `DATABASE_URL`. Con `verify-full` se comprueba también que el servidor es el que dice ser; si su certificado no lo firma una autoridad conocida por el sistema, `sslrootcert` dice cuál es. Con `require` se cifra sin comprobarlo. Si no se escribe, se cifra solo si la base lo admite, y al arrancar se avisa cuando la base está en otra máquina.

Al arrancar por primera vez crea las tablas. Si las declaraciones `data` cambian después, se niega a arrancar y no toca nada: hay que migrar.

`GET /health` responde 200 con `{"status": "ok"}` si la base contesta, y 503 si no. No aparece en la huella. Si el programa declara esa ruta, vale la suya.

Al recibir `SIGTERM` o Ctrl+C deja de aceptar peticiones y termina las que están en marcha, con 8 segundos como mucho.

## 15. Migraciones

```
imprint migrate <archivo> [--apply] [--drop Dato[.campo]]...
```

Compara el programa con la base de `DATABASE_URL`. Sin `--apply` solo muestra el plan. Con `--apply` lo ejecuta en una transacción: se hace todo o nada.
Cada cambio aparece como `ok` o `no`, con el motivo. Si hay algún `no`, no se cambia nada y el comando termina con error.
El servidor compilado también acepta `migrate`, para usarlo donde no está el compilador.

| Cambio | Se aplica |
|---|---|
| Dato nuevo; campo nuevo opcional o con valor por defecto; límites más amplios; más opciones; poner o cambiar el valor por defecto; quitar `cascade` | Siempre, también con el servidor en marcha |
| Hacer opcional un campo; quitar el valor por defecto de un campo obligatorio; poner `cascade`; quitar `unique` | Siempre, con el servidor parado |
| Límites más estrechos; menos opciones; añadir `unique` (tampoco con textos de más de 2600 bytes); hacer obligatorio un campo | Si todos los registros cumplen |
| Campo nuevo obligatorio sin valor por defecto | Si no hay registros. Si los hay, se rellena con `from`, o se añade con `= valor`, se migra y después se puede quitar el valor |
| Campo nuevo con `from` | Si todos los registros dan un valor válido, con el servidor parado |
| Cambiar el nombre | Con `was` |
| Quitar un dato o un campo | Con `--drop` y su nombre. El plan dice cuánto se perdería |
| `Int` o `Choice` a `Text`; `Text` a `Int` o `Choice` | Si todos los registros se pueden convertir, con el servidor parado |
| Otro cambio de tipo | Nunca. Se añade otro campo con otro nombre |

El orden de las declaraciones, `private` y los límites de un `Secret` no cambian la base. Los límites nuevos de un `Secret` valen para los que se guarden después.

**`was`** dice cómo se llamaba algo, para no confundir un cambio de nombre con quitar una cosa y añadir otra:

```imprint
data Article was Post {
  headline: Text(1..120) was title
}
```

Si la base ya tiene el nombre nuevo, `was` no hace nada, y se puede quitar cuando todas las bases estén migradas. El nombre anterior no puede seguir declarado:

```imprint
data Article {
  title: Text
  headline: Text was title
}
# error: title is still declared
```

**Cambiar de tipo** es solo escribir el tipo nuevo. Un `Text` pasa a `Int` si está escrito como lo escribiría Imprint: `"42"` o `"-3"`, pero no `"007"`, `"+5"` ni `" 42"`, porque al convertirlos se perdería cómo estaban.

**`from`** calcula un campo nuevo para los registros que ya existen:

```imprint
data Product {
  name: Text(1..120)
  cents: Int
  euros: Int from cents / 100
  label: Text(1..200) from name + " #" + id
}
```

- Se calcula una sola vez, al añadir el campo. Si la base ya lo tiene, o es nueva, no hace nada: se puede quitar cuando todas las bases estén migradas.
- No es un campo que se recalcule solo: si `cents` cambia, `euros` no. Un registro nuevo debe traer su valor.
- Admite lo que un `where`: los campos del registro, los de otros a través de una referencia (`from author.name`), valores escritos, cálculos y comparaciones. No admite `now` ni nada de una ruta.
- Si el resultado es `none`, se usa el valor por defecto del campo. Si no lo tiene y el campo es obligatorio, no se migra.
- Los campos que usa deben estar ya en la base y seguir declarados. Para sustituir un campo por otro se migra dos veces: primero se añade el nuevo con `from` y luego se quita el anterior con `--drop`.

```imprint
data Product {
  cents: Int
  price: Int from price / 100
}
# error: price cannot be calculated from itself
```

**Con el servidor en marcha.** Los cambios de la primera fila se pueden aplicar mientras la versión anterior atiende peticiones, pero esa versión ya no podrá volver a arrancar.
Los demás la harían fallar o hacer lo que no hacía: por ejemplo, borrar en cascada. El plan los marca con `[with the server stopped]`, y `--apply` se niega mientras haya un servidor conectado a la base. Un servidor generado antes de que existiera esta comprobación no se detecta.
Cambiar nombres o tipos y quitar cosas exige además que no queden llamadas a servicios pendientes.
La migración necesita todas las tablas a la vez y nunca espera reteniendo alguna. Si no las consigue en unos 10 segundos, se abandona sin cambiar nada. El plan sin `--apply` espera ese tiempo como mucho por cada tabla.

Las sesiones se conservan, también si cambia el nombre del dato. Si se quita el dato, se cierran.

Una base creada antes de que existieran las migraciones se reconoce al arrancar o migrar con el mismo programa con el que se creó.

## 16. Lo que todavía no hay

- Reglas que se cumplan siempre sin escribir `need`, y condiciones que calculen, sigan referencias o reciban valores.
- Campos que se recalculan solos, y condiciones dentro de `from`.
- Decimales, ordenar por un cálculo, por varios campos o por uno que no sea `Bool`, y cambiar mayúsculas, cortar o reemplazar textos.
- Restar dos tiempos, meses y años.
- Nombres privados de un archivo, y paquetes de otros.
