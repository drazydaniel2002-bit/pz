# Un juego falso para las pruebas

El motor lee del `projectzomboid.jar` instalado muchas de las cosas que el juego escribe en su código
(opciones de partida, teclas, ficheros, trucos), y el juego cambia la forma de escribirlas de una versión
a otra. `zombie/` es código propio, hecho para probar esa lectura con clases de Java compiladas de verdad:
los nombres de las clases son los que el motor busca, y todo lo demás está inventado. Aquí no hay nada de
Project Zomboid.

`falso.zip` es el resultado de compilarlo:

    javac -g:none -d clases $(find zombie -name '*.java') && jar --create --no-manifest --file falso.zip -C clases .
