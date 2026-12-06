//! Runs small `csprogs.dat`s, compiled from QuakeC in these tests with fteqcc, to check that CSQC
//! builtins behave like they do in FTEQW.
//!
//! The QuakeC is compiled against Quake's system defs (`tests/csqc/sys.qc`, which gives simple
//! CSQC's CRC) and the core CSQC builtins (`tests/csqc/builtins.qc`). Each test stores its results
//! in globals, which are then checked from Rust.
//!
//! fteqcc is found from `$FTEQCC`, `~/.ericw-tools/fteqcc` or `$PATH`. If it isn't found, the tests
//! are skipped (they pass without doing anything).

// Not every helper is used here.
#[allow(dead_code)]
mod common;

use std::{
    path::{Path, PathBuf},
    process::Command as Process,
};

use bevy::prelude::*;
use bevy_mod_commands::PendingCommands;
use bevy_mod_scripting::{
    asset::ScriptAsset,
    bindings::NamespaceBuilder,
    core::script::{ScriptComponent, ScriptContexts},
    script::ScriptAttachment,
};
use bevy_mod_scripting_qcvm::{QcEntity, QcScriptingPlugin, QcVmEntities, qcvm};
use common::{MAX_LOAD_FRAMES, build_app};
use seismon::{
    client::{
        ClientRoot,
        csqc::{
            self, Csqc, CsqcMode, call_entry, draw::CsqcDrawList, hooks::CsqcCommands,
            scene::CsqcScene,
        },
    },
    common::{
        qc::{CsqcBuiltins, QcStorage, QcValue, with_vm_ctx},
        script::{self, ScriptSchema},
        wad::{Palette, PaletteLoader, QPicLoader},
        world::{collision::Collision, hull::BrushModel, model::Model},
    },
};

const SYS_QC: &str = include_str!("csqc/sys.qc");
const BUILTINS_QC: &str = include_str!("csqc/builtins.qc");

/// The system functions that Quake's defs declare, which every `progs.dat` must define.
const SYS_FUNCTIONS: &str = "
void() main = {}; void() StartFrame = {}; void() PlayerPreThink = {};
void() PlayerPostThink = {}; void() ClientKill = {}; void() ClientConnect = {};
void() PutClientInServer = {}; void() ClientDisconnect = {}; void() SetNewParms = {};
void() SetChangeParms = {};
void(vector size, float scoresshown) CSQC_DrawHud = {};
";

fn fteqcc() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("FTEQCC") {
        return Some(path.into());
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = Path::new(&home).join(".ericw-tools/fteqcc");
        if path.is_file() {
            return Some(path);
        }
    }
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|dir| Path::new(dir).join("fteqcc"))
        .find(|path| path.is_file())
}

/// A CSQC VM running a `csprogs.dat` compiled from test QuakeC.
struct TestCsqc {
    app: App,
    worldspawn: Entity,
    game_dir: PathBuf,
}

impl Drop for TestCsqc {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.game_dir.parent().unwrap());
    }
}

impl TestCsqc {
    /// Compiles `source` and loads it as CSQC, or returns `None` if there's no fteqcc. `files`
    /// are written to the game directory first.
    fn new(name: &str, source: &str, files: &[(&str, &[u8])]) -> Option<Self> {
        let Some(fteqcc) = fteqcc() else {
            eprintln!("Skipping: fteqcc wasn't found");
            return None;
        };

        let root = std::env::temp_dir().join(format!("seismon-csqc-{name}-{}", std::process::id()));
        let (src, game_dir) = (root.join("src"), root.join("id1"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();
        for (path, contents) in files {
            let path = game_dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }

        std::fs::write(src.join("sys.qc"), SYS_QC).unwrap();
        std::fs::write(src.join("builtins.qc"), BUILTINS_QC).unwrap();
        std::fs::write(src.join("test.qc"), format!("{SYS_FUNCTIONS}\n{source}")).unwrap();
        std::fs::write(src.join("progs.src"), "../id1/csprogs.dat\nsys.qc\nbuiltins.qc\ntest.qc\n")
            .unwrap();
        let output = Process::new(fteqcc)
            .arg("-srcfile")
            .arg("progs.src")
            .current_dir(&src)
            .output()
            .unwrap();
        assert!(
            game_dir.join("csprogs.dat").is_file(),
            "fteqcc failed:\n{}",
            String::from_utf8_lossy(&output.stdout)
        );

        let mut app = build_app(game_dir.clone()).app;
        csqc::register_builtins(app.world_mut());
        app.init_resource::<CsqcDrawList>()
            .init_resource::<CsqcScene>()
            .init_resource::<CsqcCommands>()
            // The client registers these, for pictures.
            .init_asset::<Palette>()
            .init_asset_loader::<PaletteLoader>()
            .init_asset_loader::<QPicLoader>();

        let handle: Handle<ScriptAsset> = app.world().resource::<AssetServer>().load("csprogs.dat");
        // CSQC uses the console of the client that it runs for.
        let client = app
            .world_mut()
            .spawn((ClientRoot, bevy_mod_commands::Registry::default(), PendingCommands::new()))
            .id();
        let worldspawn = script::qc::spawn_vm(
            app.world_mut(),
            handle,
            csqc::vm_config(),
            (QcEntity, ChildOf(client)),
        );

        let schema = (0..)
            .find_map(|frame| {
                assert!(frame < MAX_LOAD_FRAMES, "csprogs.dat didn't load");
                app.update();
                app.world().get::<ScriptSchema>(worldspawn).cloned()
            })
            .unwrap();

        csqc::storage::init_storage(app.world_mut(), worldspawn, &schema);
        app.world_mut().insert_resource(Csqc { worldspawn, mode: CsqcMode::Simple });

        Some(Self { app, worldspawn, game_dir })
    }

    /// Calls the QuakeC function `name`, which must succeed.
    fn call(&mut self, name: &str) {
        call_entry(self.app.world_mut(), name, vec![]);
        assert!(self.app.world().contains_resource::<Csqc>(), "{name} failed, so CSQC shut down");
    }

    /// The global `name`: one that the engine stores, or else one that the test's QuakeC defines
    /// for its results (which only the VM has, so these tests read it from the QuakeC VM).
    fn global(&self, name: &str) -> QcValue {
        let world = self.app.world();
        let storage = world.get::<QcStorage>(self.worldspawn).unwrap().0.clone();
        if let Some(value) =
            storage.global(world, name).and_then(|global| storage.get_global(world, global).ok())
        {
            return value;
        }

        let progs = world.get::<ScriptComponent>(self.worldspawn).unwrap()[0].clone();
        let attachment = ScriptAttachment::EntityScript(self.worldspawn, progs);
        let contexts = world.resource::<ScriptContexts<QcScriptingPlugin>>().read();
        let vm = contexts.get_context(&attachment).unwrap().as_loaded().unwrap().lock().clone();
        match vm.vm_global(name).unwrap_or_else(|| panic!("{name} isn't a global")) {
            Ok(qcvm::Value::Float(f)) => QcValue::Float(f),
            Ok(qcvm::Value::Vector(v)) => QcValue::Vector(v.to_array().into()),
            Ok(qcvm::Value::String(s)) => QcValue::String(s),
            Ok(qcvm::Value::Entity(e)) => QcValue::Entity(vm.value_entity(e)),
            Ok(other) => panic!("{name} is {other:?}"),
            Err(e) => panic!("{name}: {e}"),
        }
    }

    fn float(&self, name: &str) -> f32 {
        match self.global(name) {
            QcValue::Float(f) => f,
            other => panic!("{name} is {other:?}"),
        }
    }

    fn vector(&self, name: &str) -> Vec3 {
        match self.global(name) {
            QcValue::Vector(v) => v,
            other => panic!("{name} is {other:?}"),
        }
    }

    fn string(&self, name: &str) -> String {
        match self.global(name) {
            QcValue::String(s) => s.to_string_lossy().unwrap_or_default().into_owned(),
            other => panic!("{name} is {other:?}"),
        }
    }

    /// Gives CSQC a world to collide with: a solid floor, whose top is at z = 0.
    fn add_floor(&mut self) {
        let floor =
            BrushModel::solid_box(Vec3::new(-1024., -1024., -64.), Vec3::new(1024., 1024., 0.))
                .unwrap();
        let collision = Collision::new(vec![Model::from_brush_model("*0", floor)]);
        csqc::physics::install_collision(self.app.world_mut(), self.worldspawn, collision);
    }

    fn entities(&self) -> Vec<Entity> {
        self.app
            .world()
            .get::<QcVmEntities>(self.worldspawn)
            .map(|e| e.iter().collect())
            .unwrap_or_default()
    }
}

#[test]
fn maths() {
    let Some(mut csqc) = TestCsqc::new(
        "maths",
        "
        float t_min, t_max, t_min3, t_bound, t_mod, t_shift, t_anglemod, t_pow, t_log, t_log2;
        vector t_cross, t_rand;
        void() test = {
            t_min = min(3, 1);
            t_max = max(3, 7, 5);
            t_min3 = min(4, 2, 8);
            t_bound = bound(0, 15, 10);
            t_mod = mod(7, 3);
            t_shift = bitshift(1, 4);
            t_anglemod = anglemod(-90);
            t_pow = pow(2, 10);
            t_log = log(1);
            t_log2 = log(8, 2);
            t_cross = crossproduct('1 0 0', '0 1 0');
            t_rand = randomvec();
            vectorvectors('0 0 1');
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.float("t_min"), 1.);
    assert_eq!(csqc.float("t_max"), 7.);
    assert_eq!(csqc.float("t_min3"), 2.);
    assert_eq!(csqc.float("t_bound"), 10.);
    assert_eq!(csqc.float("t_mod"), 1.);
    assert_eq!(csqc.float("t_shift"), 16.);
    assert_eq!(csqc.float("t_anglemod"), 270.);
    assert_eq!(csqc.float("t_pow"), 1024.);
    assert_eq!(csqc.float("t_log"), 0.);
    assert!((csqc.float("t_log2") - 3.).abs() < 1e-5);
    assert_eq!(csqc.vector("t_cross"), Vec3::Z);
    assert!(csqc.vector("t_rand").length() < 1.);
    assert_eq!(csqc.vector("v_forward"), Vec3::Z);
    assert_eq!(csqc.vector("v_right"), Vec3::NEG_Y);
}

#[test]
fn strings() {
    let Some(mut csqc) = TestCsqc::new(
        "strings",
        "
        string t_cat, t_sub, t_fmt, t_upper, t_replace, t_pad, t_trim, t_info, t_decol, t_chr;
        string t_etos, t_itos, t_htos, t_digest;
        float t_len, t_ofs, t_cmp, t_casecmp, t_ncmp, t_chr2, t_stof, t_nocol, t_crc;
        vector t_stov;
        void() test = {
            t_cat = strcat(\"a\", \"b\", \"c\");
            t_len = strlen(t_cat);
            t_sub = substring(\"hello\", 1, 3);
            t_ofs = strstrofs(\"abcabc\", \"c\", 3);
            t_fmt = sprintf(\"%d|%5.2f|%s|%v|%x\", 42, 1.23456, \"str\", '1 2 3', 255);
            t_upper = strtoupper(\"Hello\");
            t_replace = strreplace(\"a\", \"o\", \"banana\");
            t_pad = strpad(-5, \"ab\");
            t_trim = strtrim(\"  x  \");
            t_info = infoget(infoadd(\"\\\\a\\\\1\", \"b\", \"2\"), \"b\");
            t_decol = strdecolorize(\"^1red^7\");
            t_nocol = strlennocol(\"^1red^7\");
            t_cmp = strncmp(\"a\", \"b\");
            t_casecmp = strcasecmp(\"ABC\", \"abc\");
            t_ncmp = strncmp(\"abcd\", \"abxx\", 2);
            t_chr = chr2str(104, 105);
            t_chr2 = str2chr(\"hi\", 1);
            t_stof = stof(\"12.5x\");
            t_stov = stov(\"'1 2 3'\");
            t_etos = etos(world);
            t_itos = itos(42);
            t_htos = htos(255);
            t_crc = crc16(0, \"123456789\");
            t_digest = digest_hex(\"SHA1\", \"abc\");
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.string("t_cat"), "abc");
    assert_eq!(csqc.float("t_len"), 3.);
    assert_eq!(csqc.string("t_sub"), "ell");
    assert_eq!(csqc.float("t_ofs"), 5.);
    assert_eq!(csqc.string("t_fmt"), "42| 1.23|str|1 2 3|ff");
    assert_eq!(csqc.string("t_upper"), "HELLO");
    assert_eq!(csqc.string("t_replace"), "bonono");
    assert_eq!(csqc.string("t_pad"), "   ab");
    assert_eq!(csqc.string("t_trim"), "x");
    assert_eq!(csqc.string("t_info"), "2");
    assert_eq!(csqc.string("t_decol"), "red");
    assert_eq!(csqc.float("t_nocol"), 3.);
    assert_eq!(csqc.float("t_cmp"), -1.);
    assert_eq!(csqc.float("t_casecmp"), 0.);
    assert_eq!(csqc.float("t_ncmp"), 0.);
    assert_eq!(csqc.string("t_chr"), "hi");
    assert_eq!(csqc.float("t_chr2"), f32::from(b'i'));
    assert_eq!(csqc.float("t_stof"), 12.5);
    assert_eq!(csqc.vector("t_stov"), Vec3::new(1., 2., 3.));
    assert_eq!(csqc.string("t_etos"), "entity 0");
    assert_eq!(csqc.string("t_itos"), "42");
    assert_eq!(csqc.string("t_htos"), "000000ff");
    assert_eq!(csqc.float("t_crc"), f32::from(0x29b1u16));
    assert_eq!(csqc.string("t_digest"), "a9993e364706816aba3e25717850c26c9cd0d89d");
}

#[test]
fn buffers_and_tokens() {
    let Some(mut csqc) = TestCsqc::new(
        "buffers",
        "
        float t_buf, t_size, t_count, t_start, t_end, t_sepcount, t_concount;
        string t_implode, t_first, t_arg, t_last, t_sep, t_con;
        void() test = {
            t_buf = buf_create();
            bufstr_add(t_buf, \"b\", 1);
            bufstr_add(t_buf, \"a\", 1);
            bufstr_set(t_buf, 3, \"c\");
            t_size = buf_getsize(t_buf);
            buf_sort(t_buf, 0, 0);
            t_implode = buf_implode(t_buf, \",\");
            t_first = bufstr_get(t_buf, 0);
            buf_del(t_buf);

            t_count = tokenize(\"foo \\\"bar baz\\\" {qux}\");
            t_arg = argv(1);
            t_last = argv(-1);
            t_start = argv_start_index(1);
            t_end = argv_end_index(1);
            t_sepcount = tokenizebyseparator(\"a,b;c\", \",\", \";\");
            t_sep = argv(2);
            t_concount = tokenize_console(\"bind {x} y\");
            t_con = argv(1);
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.float("t_buf"), 1.);
    assert_eq!(csqc.float("t_size"), 4.);
    assert_eq!(csqc.string("t_implode"), "a,b,c");
    assert_eq!(csqc.string("t_first"), "a");
    assert_eq!(csqc.float("t_count"), 5.);
    assert_eq!(csqc.string("t_arg"), "bar baz");
    assert_eq!(csqc.string("t_last"), "}");
    assert_eq!((csqc.float("t_start"), csqc.float("t_end")), (4., 13.));
    assert_eq!(csqc.float("t_sepcount"), 3.);
    assert_eq!(csqc.string("t_sep"), "c");
    assert_eq!(csqc.float("t_concount"), 3.);
    assert_eq!(csqc.string("t_con"), "{x}");
}

#[test]
fn cvars() {
    let Some(mut csqc) = TestCsqc::new(
        "cvars",
        "
        float t_registered, t_again, t_type, t_missing, t_check;
        string t_value, t_default;
        void() test = {
            t_registered = registercvar(\"cl_test\", \"hello world\", 0);
            t_again = registercvar(\"cl_test\", \"x\", 0);
            cvar_set(\"cl_test\", \"changed\");
            t_value = cvar_string(\"cl_test\");
            t_default = cvar_defstring(\"cl_test\");
            t_type = cvar_type(\"cl_test\");
            t_missing = cvar_type(\"cl_doesnt_exist\");
            t_check = checkcommand(\"cl_test\");
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.float("t_registered"), 1.);
    assert_eq!(csqc.float("t_again"), 0.);
    assert_eq!(csqc.string("t_value"), "changed");
    assert_eq!(csqc.string("t_default"), "hello world");
    // Exists, with a description, but not created by the engine.
    assert_eq!(csqc.float("t_type"), 17.);
    assert_eq!(csqc.float("t_missing"), 0.);
    assert_eq!(csqc.float("t_check"), 3.);
}

#[test]
fn entities() {
    let Some(mut csqc) = TestCsqc::new(
        "entities",
        "
        .float flagsfield;
        entity t_a, t_b, t_c, t_chain, t_copy, t_flags, t_num;
        float t_chainlen, t_fieldnum, t_parsed, t_freed, t_numfields;
        string t_fieldstr, t_fieldname;
        void() test = {
            t_a = spawn(); t_a.classname = \"thing\"; t_a.flagsfield = 4;
            t_b = spawn(); t_b.classname = \"other\";
            t_c = spawn(); t_c.classname = \"thing\"; t_c.origin = '1 2 3';

            t_chain = findchain(classname, \"thing\");
            entity e = t_chain;
            while (e) { t_chainlen = t_chainlen + 1; e = e.chain; }

            t_flags = findflags(world, flagsfield, 4);
            t_copy = copyentity(t_c);
            t_num = edict_num(num_for_edict(t_b));

            t_fieldnum = findentityfield(\"origin\");
            t_fieldname = entityfieldname(t_fieldnum);
            t_fieldstr = getentityfieldstring(t_fieldnum, t_c);
            t_numfields = numentityfields();

            t_parsed = parseentitydata(t_b, \"{ \\\"classname\\\" \\\"parsed\\\" \\\"angle\\\" \\\"90\\\" }\");
            remove(t_a);
            t_freed = wasfreed(t_a);
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.entities().len(), 3);
    assert_eq!(csqc.float("t_chainlen"), 2.);
    assert_eq!(csqc.global("t_flags"), csqc.global("t_a"));
    assert_ne!(csqc.global("t_copy"), csqc.global("t_c"));
    assert_eq!(csqc.global("t_num"), csqc.global("t_b"));
    assert_eq!(csqc.string("t_fieldname"), "origin");
    assert_eq!(csqc.string("t_fieldstr"), "1 2 3");
    assert!(csqc.float("t_numfields") > 0.);
    assert!(csqc.float("t_parsed") > 0.);
    assert_eq!(csqc.float("t_freed"), 1.);

    let storage = csqc.app.world().get::<QcStorage>(csqc.worldspawn).unwrap().0.clone();
    let QcValue::Entity(b) = csqc.global("t_b") else { panic!() };
    let QcValue::Entity(copy) = csqc.global("t_copy") else { panic!() };
    let world = csqc.app.world();
    assert_eq!(
        storage.get_field(world, b, storage.field(world, "classname").unwrap()).unwrap(),
        QcValue::String("parsed".into())
    );
    assert_eq!(
        storage.get_field(world, b, storage.field(world, "angles").unwrap()).unwrap(),
        QcValue::Vector(Vec3::new(0., 90., 0.))
    );
    assert_eq!(
        storage.get_field(world, copy, storage.field(world, "origin").unwrap()).unwrap(),
        QcValue::Vector(Vec3::new(1., 2., 3.))
    );
}

#[test]
fn functions_and_extensions() {
    let Some(mut csqc) = TestCsqc::new(
        "functions",
        "
        float t_called, t_isfunc, t_notfunc, t_ext, t_noext, t_builtin;
        void(float x, string s) t_target = { if (s == \"yes\") t_called = x; };
        void() test = {
            callfunction(5, \"yes\", \"t_target\");
            callfunction(\"doesnt_exist\");
            t_isfunc = isfunction(\"t_target\");
            t_notfunc = isfunction(\"doesnt_exist\");
            t_ext = checkextension(\"DP_QC_SPRINTF\");
            t_noext = checkextension(\"DP_NOT_A_THING\");
            t_builtin = checkbuiltin(strlen);
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.float("t_called"), 5.);
    assert_eq!(csqc.float("t_isfunc"), 1.);
    assert_eq!(csqc.float("t_notfunc"), 0.);
    assert_eq!(csqc.float("t_ext"), 1.);
    assert_eq!(csqc.float("t_noext"), 0.);
    assert_eq!(csqc.float("t_builtin"), 1.);
}

#[test]
fn client_state() {
    let Some(mut csqc) = TestCsqc::new(
        "client",
        "
        string t_space, t_mouse, t_bind, t_keys, t_keysex, t_unknown, t_constate, t_token1;
        string t_token2, t_token3, t_player;
        float t_spacenum, t_badnum, t_set, t_stat, t_demo, t_hcount, t_hkey, t_hkey2, t_hsort;
        void() test = {
            t_space = keynumtostring(32);
            t_mouse = keynumtostring(512);
            t_unknown = keynumtostring(1);
            t_spacenum = stringtokeynum(\"SPACE\");
            t_badnum = stringtokeynum(\"NOTAKEY\");
            t_set = setkeybind(98, \"+csqc_test\");
            t_bind = getkeybind(98);
            t_keys = findkeysforcommand(\"+csqc_test\");
            t_keysex = findkeysforcommandex(\"+csqc_test\");
            registercommand(\"csqc_cmd\");

            t_stat = getstati(0);
            t_demo = isdemo();
            t_constate = serverkey(\"constate\");
            t_player = getplayerkeyvalue(0, \"name\");

            t_hcount = gethostcachevalue(1);
            t_hkey = gethostcacheindexforkey(\"map\");
            t_hkey2 = gethostcacheindexforkey(\"custom\");
            sethostcachesort(2, 1);
            t_hsort = gethostcachevalue(7);

            getentitytoken(\"{ \\\"classname\\\" \\\"worldspawn\\\" }\");
            t_token1 = getentitytoken();
            t_token2 = getentitytoken();
            t_token3 = getentitytoken();
        };
        ",
        &[],
    ) else {
        return;
    };
    csqc.app.init_resource::<seismon::client::input::game::GameInput>();

    csqc.call("test");
    assert_eq!(csqc.string("t_space"), "SPACE");
    assert_eq!(csqc.string("t_mouse"), "MOUSE1");
    assert_eq!(csqc.string("t_unknown"), "<UNKNOWN KEYNUM>");
    assert_eq!(csqc.float("t_spacenum"), 32.);
    assert_eq!(csqc.float("t_badnum"), -1.);
    assert_eq!(csqc.float("t_set"), 1.);
    assert_eq!(csqc.string("t_bind"), "+csqc_test");
    assert_eq!(csqc.string("t_keys"), " '98' '-1'");
    assert_eq!(csqc.string("t_keysex"), "b");
    assert!(csqc.app.world().resource::<CsqcCommands>().0.contains("csqc_cmd"));

    assert_eq!(csqc.float("t_stat"), 0.);
    assert_eq!(csqc.float("t_demo"), 0.);
    assert_eq!(csqc.string("t_constate"), "disconnected");
    assert!(matches!(csqc.global("t_player"), QcValue::String(s) if s.is_null()));

    assert_eq!(csqc.float("t_hcount"), 0.);
    assert_eq!(csqc.float("t_hkey"), 1.);
    assert_eq!(csqc.float("t_hkey2"), 279.);
    assert_eq!(csqc.float("t_hsort"), 1.);

    assert_eq!(csqc.string("t_token1"), "{");
    assert_eq!(csqc.string("t_token2"), "classname");
    assert_eq!(csqc.string("t_token3"), "worldspawn");
}

#[test]
fn drawing() {
    // Pictures are tested in `pictures`.
    let Some(mut csqc) = TestCsqc::new(
        "drawing",
        "
        float t_cached, t_width, t_width_raw;
        void() test = {
            t_cached = iscachedpic(\"gfx/test\");
            t_width = stringwidth(\"^1ab^7c\", 1, '8 8 0');
            t_width_raw = stringwidth(\"^1ab^7c\", 0, '8 8 0');

            drawfill('0 0 0', '5 5 0', '1 0 0', 0.5, 0);
            drawsetcliparea(1, 2, 3, 4);
            drawstring('0 0 0', \"a^1b\", '8 8 0', '1 1 1', 1, 0);
            drawresetcliparea();
            drawcharacter('0 0 0', 65, '8 8 0', '1 1 1', 1, 0);
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.float("t_cached"), 0.);
    assert_eq!(csqc.float("t_width"), 24.);
    assert_eq!(csqc.float("t_width_raw"), 56.);

    use seismon::client::csqc::draw::DrawCmd;
    let cmds = &csqc.app.world().resource::<CsqcDrawList>().cmds;
    let kinds = cmds
        .iter()
        .map(|cmd| match cmd {
            DrawCmd::Pic { .. } => "pic",
            DrawCmd::SubPic { .. } => "subpic",
            DrawCmd::Fill { .. } => "fill",
            DrawCmd::String { .. } => "string",
            DrawCmd::ClipArea { .. } => "clip",
            DrawCmd::ResetClip => "reset",
        })
        .collect::<Vec<_>>();
    assert_eq!(kinds, ["fill", "clip", "string", "string", "reset", "string"]);
    let DrawCmd::Fill { pos, size, .. } = &cmds[0] else { unreachable!() };
    assert_eq!((*pos, *size), (Vec2::ZERO, Vec2::new(5., 5.)));
}

#[test]
fn pictures() {
    // A 4x2 `.lmp`, and the palette that `.lmp`s need.
    let palette = [0u8; 768];
    let pic = [&4u32.to_le_bytes()[..], &2u32.to_le_bytes(), &[0; 8]].concat();
    let Some(mut csqc) = TestCsqc::new(
        "pictures",
        "
        string t_precached;
        float t_cached;
        vector t_size, t_missing;
        void() precache = {
            t_precached = precache_pic(\"gfx/test.lmp\");
            t_cached = iscachedpic(\"gfx/test.lmp\");
        };
        void() query = {
            t_cached = iscachedpic(\"gfx/test.lmp\");
            t_size = drawgetimagesize(\"gfx/test.lmp\");
        };
        void() missing = {
            t_missing = drawgetimagesize(\"gfx/missing.lmp\");
        };
        void() draw = {
            drawpic('1 2 0', \"gfx/test.lmp\", '3 4 0', '1 1 1', 1, 0);
            drawsubpic('0 0 0', '2 2 0', \"gfx/test.lmp\", '0.5 0 0', '0.5 1 0', '1 1 1', 1, 0);
        };
        ",
        &[("gfx/palette.lmp", &palette), ("gfx/test.lmp", &pic)],
    ) else {
        return;
    };

    /// Calls `name` as if it were the frame's drawing, returning whether it used an image that
    /// hadn't loaded yet.
    fn call_frame(csqc: &mut TestCsqc, name: &str) -> bool {
        csqc.app.world_mut().resource_mut::<CsqcDrawList>().clear();
        csqc.call(name);
        csqc.app.world().resource::<CsqcDrawList>().uses_pending_asset
    }

    // Precaching starts loading the image, and `CSQC_Init` would wait for it.
    csqc.call("precache");
    assert_eq!(csqc.string("t_precached"), "gfx/test.lmp");
    assert_eq!(csqc.float("t_cached"), 0.);
    assert!(csqc::precaches_loading(csqc.app.world(), csqc.worldspawn));

    // Until it has loaded, its size is a placeholder, and the frame isn't shown.
    assert!(call_frame(&mut csqc, "query"));
    assert_eq!(csqc.vector("t_size"), Vec3::ZERO);

    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "gfx/test.lmp didn't load");
        if !csqc::precaches_loading(csqc.app.world(), csqc.worldspawn) {
            break;
        }
        csqc.app.update();
    }
    assert!(!call_frame(&mut csqc, "query"));
    assert_eq!(csqc.float("t_cached"), 1.);
    assert_eq!(csqc.vector("t_size"), Vec3::new(4., 2., 0.));

    // A missing image is pending until it fails to load, and then has no size. It doesn't block
    // loading or shut CSQC down.
    for frame in 0.. {
        assert!(frame < MAX_LOAD_FRAMES, "gfx/missing.lmp didn't fail to load");
        if !call_frame(&mut csqc, "missing") {
            break;
        }
        csqc.app.update();
    }
    assert_eq!(csqc.vector("t_missing"), Vec3::ZERO);
    assert!(!csqc::precaches_loading(csqc.app.world(), csqc.worldspawn));

    use seismon::client::csqc::draw::DrawCmd;
    assert!(!call_frame(&mut csqc, "draw"));
    let cmds = &csqc.app.world().resource::<CsqcDrawList>().cmds;
    let [DrawCmd::Pic { pos, size, .. }, DrawCmd::SubPic { src_pos, src_size, .. }] = &cmds[..]
    else {
        panic!("{cmds:?}");
    };
    assert_eq!((*pos, *size), (Vec2::new(1., 2.), Vec2::new(3., 4.)));
    assert_eq!((*src_pos, *src_size), (Vec2::new(0.5, 0.), Vec2::new(0.5, 1.)));
}

#[test]
fn physics() {
    let Some(mut csqc) = TestCsqc::new(
        "physics",
        "
        // FTEQW's input globals and player movement flags.
        vector input_movevalues, input_angles;
        float input_buttons, input_timelength;
        .float pmove_flags;

        entity t_box, t_mon, t_toss, t_trigger, t_mover, t_player, t_touched_by;
        float t_frac, t_frac2, t_hit_box, t_solid, t_empty, t_dropped, t_bottom, t_walked, t_toss_z;
        float t_jump_vel, t_jump_flags, t_no_floor;
        vector t_endpos, t_normal, t_absmin, t_size, t_mon_dropped, t_mon_walked, t_player_org;

        void() trigger_touch = { t_touched_by = other; };

        void() test = {
            traceline('0 0 100', '0 0 -100', 1, world);
            t_frac = trace_fraction; t_endpos = trace_endpos; t_normal = trace_plane_normal;
            t_solid = pointcontents('0 0 -10');
            t_empty = pointcontents('0 0 10');

            t_box = spawn();
            t_box.solid = 2; // SOLID_BBOX
            setorigin(t_box, '200 0 0');
            setsize(t_box, '-16 -16 0', '16 16 56');
            t_absmin = t_box.absmin; t_size = t_box.size;
            traceline('100 0 20', '300 0 20', 0, world);
            t_frac2 = trace_fraction; t_hit_box = trace_ent == t_box;

            t_mon = spawn();
            t_mon.solid = 3; t_mon.movetype = 4; t_mon.flags = 32; // SLIDEBOX, STEP, FL_MONSTER
            setsize(t_mon, '-16 -16 -24', '16 16 40');
            setorigin(t_mon, '0 0 100');
            self = t_mon;
            t_dropped = droptofloor(); t_mon_dropped = t_mon.origin;
            t_bottom = checkbottom(t_mon);
            t_walked = walkmove(0, 10); t_mon_walked = t_mon.origin;

            t_toss = spawn();
            setorigin(t_toss, '0 -200 100');
            t_toss.velocity = '0 0 100';
            tracetoss(t_toss, world);
            t_toss_z = trace_endpos_z;

            t_trigger = spawn();
            t_trigger.solid = 1; t_trigger.touch = trigger_touch; // SOLID_TRIGGER
            setsize(t_trigger, '-32 -32 -32', '32 32 32');
            setorigin(t_trigger, '500 0 32');
            t_mover = spawn();
            t_mover.solid = 2;
            setsize(t_mover, '-8 -8 -8', '8 8 8');
            touchtriggers(t_mover, '500 0 32');

            t_player = spawn();
            t_player.solid = 3; t_player.movetype = 3; t_player.flags = 512; // WALK, FL_ONGROUND
            setsize(t_player, '-16 -16 -24', '16 16 32');
            setorigin(t_player, '-200 0 24');
            input_movevalues = '320 0 0'; input_angles = '0 0 0'; input_timelength = 0.05;
            float i;
            for (i = 0; i < 10; i++)
                runstandardplayerphysics(t_player);
            t_player_org = t_player.origin;

            input_buttons = 2;
            runstandardplayerphysics(t_player);
            t_jump_vel = t_player.velocity_z; t_jump_flags = t_player.pmove_flags;
        };

        void() no_floor = {
            traceline('0 0 100', '0 0 -100', 1, world);
            t_no_floor = trace_fraction;
        };
        ",
        &[],
    ) else {
        return;
    };

    // Without a map, there's nothing to hit.
    csqc.call("no_floor");
    assert_eq!(csqc.float("t_no_floor"), 1.);

    csqc.add_floor();
    csqc.call("test");
    assert!((csqc.float("t_frac") - 0.5).abs() < 0.01);
    assert!(csqc.vector("t_endpos").z.abs() < 0.1);
    assert_eq!(csqc.vector("t_normal"), Vec3::Z);
    assert_eq!(csqc.float("t_solid"), -2.);
    assert_eq!(csqc.float("t_empty"), -1.);

    assert_eq!(csqc.vector("t_absmin"), Vec3::new(183., -17., -1.));
    assert_eq!(csqc.vector("t_size"), Vec3::new(32., 32., 56.));
    assert!((csqc.float("t_frac2") - 84. / 200.).abs() < 0.01);
    assert_eq!(csqc.float("t_hit_box"), 1.);

    assert_eq!(csqc.float("t_dropped"), 1.);
    assert!((csqc.vector("t_mon_dropped").z - 24.).abs() < 0.1);
    assert_eq!(csqc.float("t_bottom"), 1.);
    assert_eq!(csqc.float("t_walked"), 1.);
    assert!((csqc.vector("t_mon_walked").x - 10.).abs() < 0.1);

    assert!(csqc.float("t_toss_z").abs() < 0.1);
    assert_eq!(csqc.global("t_touched_by"), csqc.global("t_mover"));

    let player = csqc.vector("t_player_org");
    assert!(player.x > -200. + 50., "the player didn't run forwards: {player}");
    assert!((player.z - 24.).abs() < 0.1, "the player left the floor: {player}");
    assert!(csqc.float("t_jump_vel") > 200.);
    assert_eq!(csqc.float("t_jump_flags"), 1.);
}

#[test]
fn scene_view() {
    let Some(mut csqc) = TestCsqc::new(
        "scene_view",
        "
        vector t_origin, t_size, t_min, t_fov, t_proj, t_unproj, t_unproj_far;
        float t_sbar, t_ret, t_world, t_hfov;
        void() test = {
            clearscene();
            t_sbar = getproperty(20); // VF_ENGINESBAR
            t_ret = setproperty(11, '1 2 3'); // VF_ORIGIN
            setproperty(15, '0 90 0'); // VF_ANGLES
            setproperty(8, '90 90 0'); // VF_FOV
            setproperty(7, '16 8 0', '640 480 0'); // VF_VIEWPORT
            setproperty(19, 0); // VF_DRAWWORLD
            t_origin = getproperty(11);
            t_size = getproperty(4); // VF_SIZE
            t_min = getproperty(1); // VF_MIN
            t_fov = getproperty(8);
            t_hfov = getproperty(9); // VF_FOV_X
            t_world = getproperty(19);
            t_proj = project('1 102 3');
            t_unproj = unproject('336 248 0');
            t_unproj_far = unproject('336 248 1');
            renderscene();
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.float("t_sbar"), 0.);
    assert_eq!(csqc.float("t_ret"), 1.);
    assert_eq!(csqc.vector("t_origin"), Vec3::new(1., 2., 3.));
    assert_eq!(csqc.vector("t_size"), Vec3::new(640., 480., 0.));
    assert_eq!(csqc.vector("t_min"), Vec3::new(16., 8., 0.));
    assert_eq!(csqc.vector("t_fov"), Vec3::new(90., 90., 0.));
    assert_eq!(csqc.float("t_hfov"), 90.);
    assert_eq!(csqc.float("t_world"), 0.);
    // Straight ahead is the middle of the view.
    let proj = csqc.vector("t_proj");
    assert!((proj.truncate() - Vec2::new(336., 248.)).length() < 1e-3, "{proj}");
    assert!(proj.z > 0. && proj.z < 1., "{proj}");
    // Depth 0 is just in front of the view (at the near plane), and 1 is far ahead of it, along
    // the view's direction.
    let unproj = csqc.vector("t_unproj");
    assert!((unproj - Vec3::new(1., 2., 3.)).length() < 1., "{unproj}");
    let far = csqc.vector("t_unproj_far");
    assert!(far.y > 100_000. && (far.x - 1.).abs() < 1. && (far.z - 3.).abs() < 1., "{far}");

    let scene = csqc.app.world().resource::<CsqcScene>();
    assert!(scene.rendered_this_frame);
    assert!(!scene.view.draw_world);
}

#[test]
fn scene_entities() {
    use bevy::ecs::system::RunSystemOnce as _;
    use seismon::client::csqc::render::{
        CsqcRenderEntity, CsqcRenderPool, CsqcStatics, render_csqc_entities,
    };

    let Some(mut csqc) = TestCsqc::new(
        "scene_entities",
        "
        .float drawmask, renderflags, scale;
        .float() predraw;
        .entity tag_entity;
        .float tag_index;

        entity t_a, t_b, t_c;
        float t_predraws, t_freed;
        float() keep = { t_predraws = t_predraws + 1; self.frame = 3; return 0; };
        float() skip = { t_predraws = t_predraws + 1; return 1; };

        void() test = {
            precache_model(\"progs/a.mdl\");
            t_a = spawn(); setmodel(t_a, \"progs/a.mdl\"); setorigin(t_a, '1 2 3');
            t_a.drawmask = 1; t_a.predraw = keep; t_a.scale = 2;
            t_b = spawn(); setmodel(t_b, \"progs/a.mdl\");
            t_b.drawmask = 1; t_b.predraw = skip;
            t_c = spawn(); setmodel(t_c, \"progs/a.mdl\"); setorigin(t_c, '0 0 1');
            t_c.drawmask = 2; t_c.renderflags = 1; // RF_VIEWMODEL

            clearscene();
            addentities(1); // MASK_ENGINE
            setattachment(t_c, t_a, \"\");
            addentity(t_c);
            makestatic(t_b);
            t_freed = wasfreed(t_b);
            renderscene();
        };
        ",
        &[],
    ) else {
        return;
    };

    csqc.call("test");
    assert_eq!(csqc.float("t_predraws"), 2.);
    assert_eq!(csqc.float("t_freed"), 1.);

    let scene = csqc.app.world().resource::<CsqcScene>();
    assert!(scene.engine_entities);
    assert!(!scene.view_model);
    let [a, c] = &scene.entities[..] else { panic!("{:?}", scene.entities) };
    // `predraw` runs before the entity is added.
    assert_eq!(a.frame, 3);
    assert_eq!(a.transform.translation, Vec3::new(1., 2., 3.));
    assert_eq!(a.transform.scale, Vec3::splat(2.));
    assert!(!a.view_model);
    // Attached to `t_a`, so it's scaled and moved by it.
    assert!(c.view_model);
    assert!((c.transform.translation - Vec3::new(1., 2., 5.)).length() < 1e-5);
    assert_eq!(csqc.app.world().resource::<CsqcStatics>().0.len(), 1);

    // The pool shows the scene's (non view model) entities and the static one.
    csqc.app.world_mut().resource_mut::<Csqc>().mode = CsqcMode::Full;
    csqc.app.init_resource::<CsqcRenderPool>();
    csqc.app.world_mut().run_system_once(render_csqc_entities).unwrap();
    let mut query =
        csqc.app.world_mut().query_filtered::<(&Transform, &Visibility), With<CsqcRenderEntity>>();
    let shown = query.iter(csqc.app.world()).filter(|(_, v)| **v != Visibility::Hidden).count();
    // There's no overlay camera for the view model.
    assert_eq!(shown, 2);

    // Without `renderscene`, nothing is shown, but the pooled entities are kept.
    csqc.app.world_mut().resource_mut::<CsqcScene>().rendered_this_frame = false;
    csqc.app.world_mut().run_system_once(render_csqc_entities).unwrap();
    let mut query = csqc.app.world_mut().query_filtered::<&Visibility, With<CsqcRenderEntity>>();
    let visibilities = query.iter(csqc.app.world()).collect::<Vec<_>>();
    assert_eq!(visibilities.len(), 2);
    assert!(visibilities.iter().all(|v| **v == Visibility::Hidden));
}

#[test]
fn sounds() {
    use bevy_seedling::prelude::AudioSample;
    use seismon::client::{
        csqc::builtins::sound::CsqcSounds,
        sound::{MixerMessage, StartSound},
    };

    let Some(mut csqc) = TestCsqc::new(
        "sounds",
        "
        entity t_ent;
        string t_precached;
        void() test = {
            t_precached = precache_sound(\"misc/a.wav\");
            t_ent = spawn();
            sound(t_ent, 2, \"misc/a.wav\", 0.5, 2);
            localsound(\"misc/b.wav\", 0, 0.25);
            SetListener('1 2 3', '0 1 0', '1 0 0', '0 0 1');
        };
        ",
        &[],
    ) else {
        return;
    };
    csqc.app.add_message::<MixerMessage>().init_asset::<AudioSample>();

    csqc.call("test");
    assert_eq!(csqc.string("t_precached"), "misc/a.wav");
    let QcValue::Entity(ent) = csqc.global("t_ent") else { panic!() };

    let messages = csqc.app.world().resource::<Messages<MixerMessage>>();
    let messages = messages.iter_current_update_messages().collect::<Vec<_>>();
    let [
        MixerMessage::StartSound(StartSound { entity, ent_channel, volume, attenuation, .. }),
        MixerMessage::StartLocalSound { volume: local_volume, .. },
    ] = &messages[..]
    else {
        panic!("{messages:?}")
    };
    assert_eq!((*entity, *ent_channel, *volume, *attenuation), (ent, 2, 0.5, 2.));
    assert_eq!(*local_volume, 0.25);

    // Both sounds were precached, once each.
    let root = csqc.worldspawn;
    assert_eq!(csqc.app.world().get::<CsqcSounds>(root).unwrap().len(), 2);

    let listener = csqc.app.world().resource::<CsqcScene>().listener.unwrap();
    assert_eq!(listener.origin, Vec3::new(1., 2., 3.));
    assert_eq!(listener.forward, Vec3::Y);
}

#[test]
fn effects_and_lights() {
    use seismon::client::{
        particles::{ParticleEvent, trails::TrailEvent},
        sound::MixerMessage,
        temp_entity::{BeamKey, StartBeam, TempEntityAssets},
    };

    let Some(mut csqc) = TestCsqc::new(
        "effects",
        "
        entity t_ent;
        float t_rocket, t_unknown;
        vector t_light;
        void() test = {
            t_rocket = particleeffectnum(\"TR_ROCKET\");
            t_unknown = particleeffectnum(\"not_an_effect\");
            t_ent = spawn();
            particle('1 2 3', '0 0 1', 4, 10);
            te_explosion('0 0 0');
            pointparticles(particleeffectnum(\"te_spike\"), '0 0 0', '0 0 0', 2);
            trailparticles(t_rocket, t_ent, '0 0 0', '0 0 100');
            te_lightning1(t_ent, '0 0 0', '0 100 0');

            // Without a connection to a level, these do nothing.
            lightstyle(0, \"az\");
            t_light = getlight('0 0 0');
        };
        ",
        &[],
    ) else {
        return;
    };
    csqc.app
        .add_message::<ParticleEvent>()
        .add_message::<TrailEvent>()
        .add_message::<StartBeam>()
        .add_message::<MixerMessage>()
        .init_asset::<bevy_seedling::prelude::AudioSample>()
        .init_asset::<bevy::world_serialization::WorldAsset>()
        .init_resource::<TempEntityAssets>();

    csqc.call("test");
    assert_eq!(csqc.float("t_rocket"), 11.);
    assert_eq!(csqc.float("t_unknown"), 0.);
    assert_eq!(csqc.vector("t_light"), Vec3::ZERO);
    let QcValue::Entity(ent) = csqc.global("t_ent") else { panic!() };

    let world = csqc.app.world();
    let particles = world.resource::<Messages<ParticleEvent>>();
    let particles = particles.iter_current_update_messages().collect::<Vec<_>>();
    assert!(
        matches!(
            &particles[..],
            [
                ParticleEvent::RunEffect { color: 4, count: 10, .. },
                ParticleEvent::Explosion { .. },
                ParticleEvent::RunEffect { color: 0, count: 20, .. },
            ]
        ),
        "{particles:?}"
    );

    let trails = world.resource::<Messages<TrailEvent>>();
    let [trail] = &trails.iter_current_update_messages().collect::<Vec<_>>()[..] else { panic!() };
    assert_eq!(trail.end, Vec3::new(0., 0., 100.));

    let beams = world.resource::<Messages<StartBeam>>();
    let [beam] = &beams.iter_current_update_messages().collect::<Vec<_>>()[..] else { panic!() };
    assert_eq!(beam.key, BeamKey::Csqc(ent));
    assert_eq!(beam.end, Vec3::new(0., 100., 0.));

    // The explosion's sound.
    assert_eq!(
        world.resource::<Messages<MixerMessage>>().iter_current_update_messages().count(),
        1
    );
}

#[test]
fn named_calls() {
    let Some(mut csqc) = TestCsqc::new(
        "named_calls",
        "
        float t_nested;
        float(float x) t_double = { return x * 2; };
        // Calls `t_double` by name from inside a builtin, while this VM is running.
        float(float x) test_call_named = #0;
        void() test = { t_nested = test_call_named(5); };
        ",
        &[],
    ) else {
        return;
    };

    // Named calls from outside the VM go through `bevy_mod_scripting`'s callback runners.
    let world = csqc.app.world_mut();
    let result = script::call_named(world, csqc.worldspawn, "t_double", [QcValue::Float(21.)]);
    assert_eq!(result.unwrap().map(|value| script::as_f32(&value)), Some(42.));
    let result = script::call_named(world, csqc.worldspawn, "doesnt_exist", []);
    assert!(result.unwrap().is_none());

    // From inside the VM, they call the function value (callbacks can't re-enter the VM).
    NamespaceBuilder::<CsqcBuiltins>::new_unregistered(csqc.app.world_mut()).register(
        "test_call_named",
        |x: f32| {
            with_vm_ctx(|ctx| {
                let result =
                    script::call_named(ctx.world, ctx.root, "t_double", [QcValue::Float(x)])?;
                Ok(result.map_or(-1., |value| script::as_f32(&value)))
            })
        },
    );
    csqc.call("test");
    assert_eq!(csqc.float("t_nested"), 10.);
}
