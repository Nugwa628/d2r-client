;; Server part of the DevTools mod: passes the commands the client sends on the mod's own channel to the game server.
;;
;; A request is a number of 4 bytes chosen by the client, then a JSON object with "op". The answer carries the same
;; number, then the JSON object of the server. The server decides which commands exist and who may use them, so this
;; module knows none of them by name.
;;
;; The server runs a command after this module returns, and hands over the result in `d2r_mod_on_world_reply`. Nothing
;; is copied: every payload arrives at 1028, which leaves room for the number in front of it.
;;
;; Rebuild: npx -p wabt wat2wasm server.wat -o server.wasm
(module
  (import "d2r_host" "world_command" (func $world_command (param i32 i32 i32 i32) (result i32)))
  (import "d2r_host" "send_mod_message" (func $send_mod_message (param i32 i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  ;; Each text leaves 4 bytes for the number.
  (data (i32.const 4) "{\"ok\":false,\"error\":\"only the host of this game may use DevTools\"}")
  (data (i32.const 132) "{\"ok\":false,\"error\":\"the server cannot run this command now\"}")

  ;; Writes the number in front of `len` bytes at `ptr` and sends both to the player, on this mod's channel.
  (func $answer (param $player i32) (param $number i32) (param $ptr i32) (param $len i32) (result i32)
    (i32.store (i32.sub (local.get $ptr) (i32.const 4)) (local.get $number))
    (call $send_mod_message (i32.const 0) (local.get $player) (i32.const 0)
      (i32.sub (local.get $ptr) (i32.const 4)) (i32.add (local.get $len) (i32.const 4))))

  ;; One message of the protocol has at most 16384 bytes.
  (func (export "d2r_mod_alloc") (param $len i32) (result i32)
    (select (i32.const 1028) (i32.const -1) (i32.le_u (local.get $len) (i32.const 16384))))

  (func (export "d2r_mod_init"))

  (func (export "d2r_mod_on_net_message") (param $player i32) (param $channel i32) (param $ptr i32) (param $len i32) (result i32)
    (local $number i32)
    (local $result i32)
    (if (i32.lt_u (local.get $len) (i32.const 5)) (then (return (i32.const -1))))
    (local.set $number (i32.load align=1 (local.get $ptr)))
    (local.set $result
      (call $world_command (local.get $player) (local.get $number)
        (i32.add (local.get $ptr) (i32.const 4)) (i32.sub (local.get $len) (i32.const 4))))
    (if (i32.eqz (local.get $result)) (then (return (i32.const 0))))
    ;; -5: not permitted.
    (if (i32.eq (local.get $result) (i32.const -5))
      (then (return (call $answer (local.get $player) (local.get $number) (i32.const 4) (i32.const 66)))))
    (call $answer (local.get $player) (local.get $number) (i32.const 132) (i32.const 61)))

  (func (export "d2r_mod_on_world_reply") (param $player i32) (param $number i32) (param $ptr i32) (param $len i32) (result i32)
    (call $answer (local.get $player) (local.get $number) (local.get $ptr) (local.get $len))))
