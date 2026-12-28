# Same scenes as Palmkiln's bench2d/bench3d and Bevy's bevymark/many_cubes.
# godot --path . -- mode=2d waves=160    |    godot --path . -- mode=3d count=160000
extends Node

const GRAVITY := 980.0
const MAX_V := 750.0
const HALF := 256.0 * 0.15 * 0.5
const DT := 1.0 / 60.0
var mode := "2d"
var waves := 50
var per_wave := 1000
var count := 160000
var warm := 2.0
var length := 8.0

var mm: MultiMesh
var pos: PackedVector2Array
var vel: PackedVector2Array
var buf: PackedFloat32Array
var cam: Camera3D
var t := 0.0
var frames := 0
var measured := 0.0
var worst := 0.0
var rng := RandomNumberGenerator.new()
var size := Vector2(1920, 1080)

func _ready():
	var args := OS.get_cmdline_user_args()
	# Android has no command line: benches/godot_android.sh pushes GODOT_ARGS=... in a file.
	var f := FileAccess.open("/storage/emulated/0/Android/data/com.palmkiln.godotbench/files/palmkiln.env", FileAccess.READ)
	if f:
		for line in f.get_as_text().split("\n"):
			if line.begins_with("GODOT_ARGS="):
				args = line.substr(11).strip_edges().split(" ", false)
	size = get_viewport().get_visible_rect().size
	for a in args:
		var kv = a.split("=")
		match kv[0]:
			"mode": mode = kv[1]
			"waves": waves = int(kv[1])
			"count": count = int(kv[1])
	rng.seed = 42
	if mode == "2d": setup_2d()
	else: setup_3d()

func setup_2d():
	var img := Image.create(256, 256, false, Image.FORMAT_RGBA8)
	for y in 256:
		for x in 256:
			var d := Vector2(x - 128, y - 140).length()
			img.set_pixel(x, y, Color(0.95, 0.95, 0.95, clamp(100.0 - d, 0.0, 1.0)))
	var tex := ImageTexture.create_from_image(img)
	mm = MultiMesh.new()
	mm.transform_format = MultiMesh.TRANSFORM_2D
	mm.use_colors = true
	var quad := QuadMesh.new()
	quad.size = Vector2(HALF * 2.0, -HALF * 2.0)
	mm.mesh = quad
	var n := waves * per_wave
	mm.instance_count = n
	pos.resize(n); vel.resize(n); buf.resize(n * 12)
	var i := 0
	for wave in range(waves - 1, -1, -1):
		var c := Color(rng.randf(), rng.randf(), rng.randf())
		for k in per_wave:
			var p := Vector2(HALF, HALF)
			var v := Vector2(MAX_V * (rng.randf() - 0.5), 0.0)
			for s in wave * 12:
				var r = step(p, v, size); p = r[0]; v = r[1]
			pos[i] = p; vel[i] = v
			buf[i * 12 + 8] = c.r; buf[i * 12 + 9] = c.g; buf[i * 12 + 10] = c.b; buf[i * 12 + 11] = 1.0
			i += 1
	var mi := MultiMeshInstance2D.new()
	mi.multimesh = mm
	mi.texture = tex
	add_child(mi)
	print("[godot2d] birds=", n, " size=", size)

func step(p: Vector2, v: Vector2, sz: Vector2) -> Array:
	p += v * DT
	v.y += GRAVITY * DT
	if (v.x > 0.0 and p.x + HALF > sz.x) or (v.x <= 0.0 and p.x - HALF < 0.0): v.x = -v.x
	if v.y > 0.0 and p.y + HALF > sz.y: v.y = -v.y
	if p.y - HALF < 0.0 and v.y < 0.0: v.y = 0.0
	return [p, v]

func setup_3d():
	var mesh := BoxMesh.new()
	mm = MultiMesh.new()
	mm.transform_format = MultiMesh.TRANSFORM_3D
	mm.mesh = mesh
	mm.instance_count = count
	var golden := 0.5 * (1.0 + sqrt(5.0))
	var radius := 500.0
	for i in count:
		var theta := TAU * (i / golden)
		var phi := acos(1.0 - 2.0 * (i + 1e-7) / (count - 1.0 + 2e-7))
		var p := Vector3(cos(theta) * sin(phi), sin(theta) * sin(phi), cos(phi)) * radius
		var up: Vector3 = Vector3.BACK if abs(p.normalized().y) > 0.999 else Vector3.UP
		mm.set_instance_transform(i, Transform3D.IDENTITY.translated(p).looking_at(Vector3.ZERO, up))
	var mi := MultiMeshInstance3D.new()
	mi.multimesh = mm
	add_child(mi)
	cam = Camera3D.new()
	cam.fov = 45.0
	cam.near = 0.1
	cam.far = 1000.0
	add_child(cam)
	var sun := DirectionalLight3D.new()
	sun.look_at_from_position(Vector3.ZERO, Vector3(0, -1, -1))
	add_child(sun)
	print("[godot3d] cubes=", count)

func _process(delta):
	var t0 := Time.get_ticks_usec()
	if mode == "2d":
		var n := pos.size()
		for i in n:
			var p := pos[i]
			var v := vel[i]
			p += v * DT
			v.y += GRAVITY * DT
			if (v.x > 0.0 and p.x + HALF > size.x) or (v.x <= 0.0 and p.x - HALF < 0.0): v.x = -v.x
			if v.y > 0.0 and p.y + HALF > size.y: v.y = -v.y
			if p.y - HALF < 0.0 and v.y < 0.0: v.y = 0.0
			pos[i] = p; vel[i] = v
			var o := i * 12
			buf[o] = 1.0; buf[o + 3] = p.x; buf[o + 5] = 1.0; buf[o + 7] = p.y
		mm.buffer = buf
	else:
		cam.global_rotate(Vector3.FORWARD, -0.15 * DT)
		cam.global_rotate(Vector3.RIGHT, 0.15 * DT)
	var script_ms := (Time.get_ticks_usec() - t0) / 1000.0
	t += delta
	if t > warm:
		frames += 1
		measured += delta
		worst = max(worst, delta)
		if t > warm + length:
			print("[godot] mode=%s frames=%d fps=%.1f frame_ms_avg=%.3f max=%.3f script_ms_last=%.3f" % [mode, frames, frames / measured, measured / frames * 1000.0, worst * 1000.0, script_ms])
			get_tree().quit()
