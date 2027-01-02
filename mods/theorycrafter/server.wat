;; Server part of the theorycrafter mod: reports every confirmed hit and kill to the client.
;;
;; A message is text: one digit (1 hit, 2 kill) followed by the JSON payload of the server hook. It goes behind
;; "damage " into the server log, which the client that hosts the game reads. The wire stays unchanged.
;;
;; The host writes a payload to the address `d2r_mod_alloc` returns, which leaves room for the digit in front.
;; Rebuild: npx -p wabt wat2wasm server.wat -o server.wasm
(module
  (import "d2r_host" "register_hook" (func $register_hook (param i32 i32 i32 i32 i32) (result i64)))
  (import "d2r_host" "log" (func $log (param i32 i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "server.combat.hit")
  (data (i32.const 32) "server.unit.killed")
  ;; Ends at the digit.
  (data (i32.const 1017) "damage ")

  (func (export "d2r_mod_alloc") (param $len i32) (result i32)
    (select (i32.const 1025) (i32.const -1) (i32.le_u (local.get $len) (i32.const 32768))))

  (func (export "d2r_mod_init")
    ;; Phase 2 runs after the phases that may change a hit.
    (drop (call $register_hook (i32.const 0) (i32.const 17) (i32.const 2) (i32.const 0) (i32.const 1)))
    (drop (call $register_hook (i32.const 32) (i32.const 18) (i32.const 2) (i32.const 0) (i32.const 2))))

  (func (export "d2r_mod_invoke") (param $callback i32) (param $ptr i32) (param $len i32) (result i64)
    ;; The callback number is the digit: 48 is "0".
    (i32.store8 (i32.const 1024) (i32.add (i32.const 48) (local.get $callback)))
    ;; Level 2 is info.
    (call $log (i32.const 2) (i32.const 1017) (i32.add (local.get $len) (i32.const 8)))
    (i64.const 0)))
