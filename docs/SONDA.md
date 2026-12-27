# La sonda de Lua

Un guion propio que juega solo: reúne un objeto de cada clase que hay en una partida (jugador, zombis, cadáveres, coches y
sus piezas, casillas, muebles, recipientes, un artículo de cada tipo…), llama a todos sus métodos de lectura y hace lo mismo
con lo que esos devuelven. Dice cuáles no aceptan a su propio objeto, que es un fallo del motor.

El repositorio no guarda archivos `.lua` (para que nunca entre uno del juego), así que hay que copiarlo a `local/sonda.lua`:

```bash
PZ_HEADLESS_LUA=local/sonda.lua cargo run --release -p pz-client -- --game-dir local/juego --cache-dir local/cache \
  --headless-frames 170 --new-game sonda --game-mode Apocalypse --map 'Muldraugh, KY' --spawn 13250,1800,0
```

En la salida, `SONDA FIN` dice cuántas clases y llamadas, y cada `SONDA … -> …` es una que no fue. Las que se quejan de un
argumento que falta («argument count», «class null», «but got null») son normales: se llama sin argumentos.

```lua
-- Calls every reader without arguments (get, is, has, can) of one object of each
-- class of a running game, and of what those give, and says which refuse their own
-- object. Run it with PZ_HEADLESS_LUA in a new game, 170 frames or more.
local n = 0
local seen, queue, names = {}, {}, {}
local function add(o, how)
    if type(o) ~= "userdata" then return end
    local mt = getmetatable(o)
    if not mt then return end
    local s = tostring(o)
    local at = string.find(s, "@", 1, true)
    local key = tostring(mt).."|"..(at and string.sub(s, 1, at - 1) or "")
    if not seen[key] then seen[key] = true; queue[#queue + 1] = {o, how, mt} end
end
local bad = {getStackTrace = true}
local calls, wrong = 0, 0
local function probe(o, how, mt)
    local done = {}
    local t = mt.__index
    local depth = 0
    while type(t) == "table" and depth < 12 do
        for k, f in pairs(t) do
            if type(k) == "string" and not done[k] and not bad[k]
                and (string.match(k, "^get[A-Z]") or string.match(k, "^is[A-Z]") or string.match(k, "^has[A-Z]") or string.match(k, "^can[A-Z]") or k == "size") then
                done[k] = true
                calls = calls + 1
                local ok, r = pcall(f, o)
                if not ok and string.find(tostring(r), "Expected object of type") == nil then
                    local ok2, r2 = pcall(f, o, 0)
                    if not ok2 and string.find(tostring(r2), "Expected object of type") then r = "con 0: "..tostring(r2) end
                    if ok2 then ok, r = true, r2 end
                end
                if ok and type(r) == "userdata" then
                    local m2 = getmetatable(r)
                    local sz = m2 and type(m2.__index) == "table" and m2.__index.size
                    if sz then
                        local oks, ns = pcall(sz, r)
                        if not oks then ok, r = false, "size: "..tostring(ns)
                        elseif ns > 0 and m2.__index.get and string.find(tostring(m2.__index.get), "unction") then
                            local okg, e = pcall(m2.__index.get, r, 0)
                            if okg then add(e, how..":"..k..":get") else print("SONDA "..how..":"..k..":get(0) -> "..string.sub(tostring(e), 1, 200)) end
                        end
                    end
                end
                if ok then
                    if r ~= nil and type(r) ~= "number" and type(r) ~= "boolean" and type(r) ~= "string" then add(r, how..":"..k) end
                else
                    local m = tostring(r)
                    if string.find(m, "xpected") or string.find(m, "lassCast") or string.find(m, "cannot be cast") or string.find(m, "eceiver") or string.find(m, "nsupported") or string.find(m, "orrow") or string.find(m, "null to primitive") == nil and string.find(m, "panic") then
                        wrong = wrong + 1
                        print("SONDA "..how..":"..k.." -> "..string.sub(m, 1, 220))
                    end
                end
            end
        end
        local up = getmetatable(t)
        t = up and up.__index
        depth = depth + 1
    end
end
Events.OnTick.Add(function()
    n = n + 1
    local p = getPlayer()
    if n == 2 then p:setGodMod(true); addZombiesInOutfit(math.floor(p:getX()) + 3, math.floor(p:getY()) + 3, 0, 6, nil, 50) end
    if n == 8 then local l = getCell():getZombieList(); for i = 0, 2 do if l:size() > i then l:get(i):Kill(p) end end end
    if n == 40 then
        add(p, "player"); add(getCell(), "cell"); add(getWorld(), "world"); add(getCore(), "core"); add(getGameTime(), "gametime"); add(getClimateManager(), "climate"); add(getScriptManager(), "scripts"); add(getSoundManager(), "sound"); add(getZomboidRadio and getZomboidRadio(), "radio"); add(getSandboxOptions(), "sandbox")
        local l = getCell():getZombieList(); if l:size() > 0 then add(l:get(0), "zombie") end
        local v = getCell():getVehicles(); if v and v:size() > 0 then add(v:get(0), "vehicle"); add(v:get(0):getScript(), "vscript"); for i = 0, v:get(0):getPartCount() - 1 do local pt = v:get(0):getPartByIndex(i); add(pt, "part"); if pt:getDoor() then add(pt:getDoor(), "vdoor") end if pt:getWindow() then add(pt:getWindow(), "vwindow") end end end
        local px, py = math.floor(p:getX()), math.floor(p:getY())
        for x = px - 60, px + 60 do for y = py - 60, py + 60 do
            local sq = getCell():getGridSquare(x, y, 0)
            if sq then
                add(sq, "square"); if sq:getRoom() then add(sq:getRoom(), "room"); add(sq:getBuilding(), "building") end
                for i = 0, sq:getObjects():size() - 1 do local o = sq:getObjects():get(i); add(o, "obj"); if o:getContainer() then add(o:getContainer(), "container") end; if o:getFluidContainer() then add(o:getFluidContainer(), "fluid") end end
                local m = sq:getStaticMovingObjects(); for i = 0, m:size() - 1 do add(m:get(i), "corpse") end
                local w = sq:getWorldObjects(); for i = 0, w:size() - 1 do add(w:get(i), "worlditem") end
            end
        end end
        local all = getScriptManager():getAllItems()
        local types, k = {}, 0
        for i = 0, all:size() - 1 do
            local s = all:get(i); local ty = tostring(s:getTypeString())
            types[ty] = (types[ty] or 0) + 1
            if types[ty] <= 4 then
                local ok, it = pcall(instanceItem, s:getFullName())
                if ok and it then add(it, "item."..ty); if it.getFluidContainer and it:getFluidContainer() then add(it:getFluidContainer(), "itemfluid") end end
            end
        end
        for _, id in ipairs({"Base.WaterBottle", "Base.PopBottle", "Base.Bag_Schoolbag", "Base.CDplayer", "Base.WalkTalkie1", "Base.Pistol", "Base.Axe", "Base.Generator", "Base.Shirt_Denim", "Base.WristWatch_Left_DigitalBlack", "Base.Key1", "Base.LouisvilleMap1"}) do local ok, it = pcall(instanceItem, id); if ok and it then add(it, id); local f = it:getFluidContainer(); if f then add(f, id..".fluid") end end end
    end
    if n >= 41 and #queue > 0 then
        for _ = 1, 6 do
            local q = table.remove(queue, 1)
            if q then names[#names + 1] = q[2]; probe(q[1], q[2], q[3]) end
        end
        if #queue == 0 then print("SONDA FIN clases "..#names.." llamadas "..calls.." mal "..wrong); print("SONDA CLASES "..table.concat(names, " ")) end
    end
end)
```
