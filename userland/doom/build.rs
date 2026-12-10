fn main() {
    println!("cargo:warning=🎮 BUILD.RS IS RUNNING - Compiling DOOM C code!");
    
    let mut build = cc::Build::new();
    build
        .target("wasm32-unknown-unknown")
        .opt_level(0)  // Disable optimizations to prevent dead code elimination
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
            "doom-src/d_main.c",
            "doom-src/d_net.c",
            "doom-src/f_finale.c",
            "doom-src/f_wipe.c",
            "doom-src/g_game.c",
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