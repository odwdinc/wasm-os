fn main() {
    println!("cargo:warning=🎮 BUILD.RS IS RUNNING - Compiling DOOM C code!");

    // Without these, cargo never re-runs this script when a .c/.h changes, so
    // edits to doom-src/ silently produce a stale libdoom.a.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=doom-src");
    println!("cargo:rerun-if-changed=stub-headers");

    let mut build = cc::Build::new();
    build
        .target("wasm32-unknown-unknown")
        // -O2, NOT -O0.  At -O0 clang gives every C variable and every SSA
        // value its own stack slot, so DOOM's functions declare up to 1089
        // locals (the kernel JIT's MAX_LOCALS is 128) and 212 of 617 functions
        // were rejected as `too_many_locals` — each leaving an empty
        // JIT_FN_TABLE slot that `emit_jit_call` calls straight through to 0.
        // -O0 also keeps one private copy of every static-inline stdlib stub
        // per translation unit, inflating the function count past MAX_FUNCS.
        // Optimising inlines those stubs, register-allocates the locals, and
        // makes the software renderer fast enough to be worth watching.
        .opt_level(2)
        // Language compatibility
        .flag("-std=gnu89")
        .flag("-Wno-implicit-int")
        .flag("-Wno-missing-field-initializers")
        .flag("-Wno-unused-but-set-variable")
        .flag("-Wno-unused-variable")
        .flag("-Wno-unused-parameter")
        .flag("-Wno-implicit-function-declaration")
        .flag("-Wno-unsequenced")          // Suppress unsequenced modification warnings
        .flag("-Wno-uninitialized")
        .flag("-Wno-sign-compare")        // Suppress sign comparison warnings
        .flag("-Wno-enum-compare")        // Suppress enum comparison warnings  
        .flag("-Wno-pointer-sign")        // Suppress pointer sign warnings
        .flag("-Wno-logical-not-parentheses")  // Suppress the ! & warning
        .flag("-Wno-unused-but-set-parameter")
        // i_wasm.c (our shim, not upstream DOOM) uses C99 for-loop initialisers,
        // which clang flags under -std=gnu89 via -Wgcc-compat even though it
        // accepts them; `force_fs_functions` is an unused keep-alive helper
        // (wasm_fs_read is called directly, so the helper is dead weight).
        .flag("-Wno-gcc-compat")
        .flag("-Wno-unused-function")
        // Force include stdlib.h to ensure malloc is declared
        .flag("-include")
        .flag("stdlib.h")
        .flag("-include")
        .flag("unistd.h")
        .flag("-include")
        .flag("fcntl.h")

        // Freestanding flags
        .flag("-ffreestanding")
        .flag("-nostdlib")
        .flag("-nostdlibinc")
        .flag("-fno-stack-protector")
        .flag("-fno-stack-check")
        // Add our stub headers as a system include path
        .flag("-isystem")
        .flag("stub-headers")        // This makes #include <stdio.h> find our stubs
        // Disable warnings
        .flag("-Wno-unused-parameter")
        .flag("-Wno-unused-variable")
        .flag("-Wno-implicit-function-declaration")
        // Define macros
        .define("__WASM_HOST__", None)
        .define("SNDSRC", "none")
        .define("LINUX", None)
        .define("stderr", "((FILE*)2)")
        .define("NORMALUNIX", None)        // Include system headers (use our stubs)
        // Define DOOM-specific macros to disable problematic code
        .define("NO_ACCESS", None)         // Disable access() checks if possible
        .define("HAVE_CONFIG_H", None)     // Assume config exists
        .include("doom-src/")
        .files(&[
            "doom-src/am_map.c",
            "doom-src/doomdef.c",
            "doom-src/doomstat.c",
            "doom-src/d_items.c",
            "doom-src/d_main.c",
            "doom-src/d_net.c",
            "doom-src/f_finale.c",
            "doom-src/f_wipe.c",
            "doom-src/g_game.c",
            "doom-src/info.c",
            "doom-src/hu_lib.c",
            "doom-src/hu_stuff.c",
            // "doom-src/i_sound.c",
            // "doom-src/i_system.c",
            // "doom-src/i_video.c",
            "doom-src/i_wasm.c",
            "doom-src/m_argv.c",
            "doom-src/m_bbox.c",
            "doom-src/m_cheat.c",
            "doom-src/m_fixed.c",
            "doom-src/m_menu.c",
            "doom-src/m_misc.c",
            "doom-src/m_random.c",
            "doom-src/p_ceilng.c",
            "doom-src/p_doors.c",
            "doom-src/p_enemy.c",
            "doom-src/p_floor.c",
            "doom-src/p_inter.c",
            "doom-src/p_lights.c",
            "doom-src/p_map.c",
            "doom-src/p_maputl.c",
            "doom-src/p_mobj.c",
            "doom-src/p_plats.c",
            "doom-src/p_pspr.c",
            "doom-src/p_saveg.c",
            "doom-src/p_setup.c",
            "doom-src/p_sight.c",
            "doom-src/p_spec.c",
            "doom-src/p_switch.c",
            "doom-src/p_telept.c",
            "doom-src/p_tick.c",
            "doom-src/p_user.c",
            "doom-src/r_bsp.c",
            "doom-src/r_data.c",
            "doom-src/r_draw.c",
            "doom-src/r_main.c",
            "doom-src/r_plane.c",
            "doom-src/r_segs.c",
            "doom-src/r_sky.c",
            "doom-src/r_things.c",
            "doom-src/s_sound.c",
            "doom-src/sounds.c",
            "doom-src/st_lib.c",
            "doom-src/st_stuff.c",
            "doom-src/tables.c",
            "doom-src/v_video.c",
            "doom-src/w_wad.c",
            "doom-src/z_zone.c",
        ])
        .compile("libdoom.a");
}