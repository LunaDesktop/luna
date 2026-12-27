//! `luna-plugin` — CLI for Luna's Lua plugin registry and installed plugins.
//!
//! Used by the Store ("Plugins" source) and useful for debugging:
//! `catalog`, `list`, `install`, `remove`, `run`, `validate`.

use std::error::Error;
use std::path::PathBuf;

use libluna_plugins::{
    default_config_dir, default_plugins_dir, fetch_catalog, install_catalog_entry,
    remove_catalog_plugin, Catalog, Placement, Plugin, PluginManager, DEFAULT_CATALOG_URL,
};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    let catalog_url = std::env::var("LUNA_PLUGIN_CATALOG")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CATALOG_URL.to_owned());

    match command {
        "catalog" => {
            let locale = arg_value(rest, "--locale")
                .or_else(|| std::env::var("LANG").ok())
                .unwrap_or_else(|| "en".to_owned());
            let category = arg_value(rest, "--category");
            let catalog = fetch_catalog(&url_or(rest, &catalog_url))?;
            for entry in catalog.by_category(category.as_deref(), &locale) {
                let manifest = &entry.manifest;
                // 5 kolumn TSV: id, nazwa, wersja, opis, kategoria (kanoniczna).
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    manifest.id,
                    manifest.display_name(&locale),
                    manifest.version,
                    clean(&manifest.display_description(&locale)),
                    clean(&manifest.category)
                );
            }
        }
        "list" | "installed" => {
            let mut manager = PluginManager::system();
            manager.refresh();
            let mut plugins: Vec<_> = manager.plugins().iter().collect();
            plugins.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
            for plugin in plugins {
                println!("{}\t{}", plugin.manifest.id, plugin.manifest.version);
            }
        }
        "updates" => {
            let catalog = fetch_catalog(&url_or(rest, &catalog_url))?;
            let manager = PluginManager::system();
            for plugin in manager.plugins() {
                if let Some(entry) = catalog
                    .plugins
                    .iter()
                    .find(|entry| entry.manifest.id == plugin.manifest.id)
                {
                    if entry.manifest.version != plugin.manifest.version {
                        println!("{}\t{}", plugin.manifest.id, entry.manifest.version);
                    }
                }
            }
        }
        "install" => {
            let id = rest
                .iter()
                .find(|arg| !arg.starts_with('-'))
                .ok_or("użycie: luna-plugin install <id>")?;
            let catalog: Catalog = fetch_catalog(&url_or(rest, &catalog_url))?;
            let entry = catalog
                .plugins
                .iter()
                .find(|entry| entry.manifest.id == *id)
                .ok_or_else(|| format!("nie znaleziono wtyczki `{id}` w katalogu"))?;
            let mut manager = PluginManager::system();
            install_catalog_entry(&mut manager, entry)?;
            println!(
                "zainstalowano {} {}",
                entry.manifest.id, entry.manifest.version
            );
        }
        "update" | "upgrade" => {
            let catalog = fetch_catalog(&url_or(rest, &catalog_url))?;
            let mut manager = PluginManager::system();
            let target = rest.iter().find(|arg| !arg.starts_with('-'));
            let mut pending: Vec<(String, String, String)> = Vec::new();
            if let Some(id) = target {
                let installed = manager
                    .plugin(id)
                    .map(|plugin| plugin.manifest.version.clone())
                    .ok_or_else(|| format!("wtyczka `{id}` nie jest zainstalowana"))?;
                let entry = catalog
                    .plugins
                    .iter()
                    .find(|entry| entry.manifest.id == *id)
                    .ok_or_else(|| format!("nie znaleziono wtyczki `{id}` w katalogu"))?;
                if entry.manifest.version == installed {
                    println!("wtyczka {id} jest aktualna ({installed})");
                    return Ok(());
                }
                pending.push(((*id).to_owned(), installed, entry.manifest.version.clone()));
            } else {
                for plugin in manager.plugins() {
                    if let Some(entry) = catalog
                        .plugins
                        .iter()
                        .find(|entry| entry.manifest.id == plugin.manifest.id)
                    {
                        if entry.manifest.version != plugin.manifest.version {
                            pending.push((
                                plugin.manifest.id.clone(),
                                plugin.manifest.version.clone(),
                                entry.manifest.version.clone(),
                            ));
                        }
                    }
                }
                if pending.is_empty() {
                    println!("brak aktualizacji");
                    return Ok(());
                }
            }
            for (id, old, new) in pending {
                let entry = catalog
                    .plugins
                    .iter()
                    .find(|entry| entry.manifest.id == id)
                    .ok_or_else(|| format!("nie znaleziono wtyczki `{id}` w katalogu"))?;
                install_catalog_entry(&mut manager, entry)?;
                println!("zaktualizowano {id}: {old} -> {new}");
            }
        }
        "remove" => {
            let id = rest
                .iter()
                .find(|arg| !arg.starts_with('-'))
                .ok_or("użycie: luna-plugin remove <id>")?;
            let mut manager = PluginManager::system();
            remove_catalog_plugin(&mut manager, id)?;
            println!("usunięto {id}");
        }
        "run" => {
            let id = rest
                .iter()
                .find(|arg| !arg.starts_with('-'))
                .ok_or("użycie: luna-plugin run <id> [--placement desktop]")?;
            let placement = arg_value(rest, "--placement")
                .and_then(|value| serde_json::from_value(serde_json::Value::String(value)).ok())
                .unwrap_or(Placement::Desktop);
            let locale = arg_value(rest, "--locale").unwrap_or_else(|| "pl".to_owned());
            let mut manager = PluginManager::system();
            let widgets = manager.render(placement, &locale);
            if let Some(widget) = widgets.iter().find(|widget| widget.plugin_id == *id) {
                println!("{}", serde_json::to_string_pretty(&widget.view)?);
            } else {
                return Err(
                    format!("wtyczka `{id}` nie deklaruje umiejscowienia {placement}").into(),
                );
            }
        }
        "validate" => {
            let dir = rest
                .iter()
                .find(|arg| !arg.starts_with('-'))
                .map(PathBuf::from)
                .ok_or("użycie: luna-plugin validate <katalog>")?;
            let plugin = Plugin::load(&dir, &default_config_dir())?;
            plugin.manifest.validate().map_err(|err| err)?;
            println!(
                "OK: {} {} ({}): {}",
                plugin.manifest.id,
                plugin.manifest.version,
                plugin
                    .manifest
                    .placements
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                plugin.manifest.display_name("pl")
            );
        }
        "dir" | "paths" => {
            println!("plugins={}", default_plugins_dir().display());
            println!("config={}", default_config_dir().display());
        }
        _ => {
            eprintln!(
                "luna-plugin — wtyczki Lua Luny\n\n\
                 Użycie:\n  \
                   luna-plugin catalog [--category K] [--locale pl]\n  \
                   luna-plugin list\n  \
                   luna-plugin updates\n  \
                   luna-plugin update [<id>]\n  \
                   luna-plugin install <id>\n  \
                   luna-plugin remove <id>\n  \
                   luna-plugin run <id> [--placement desktop] [--locale pl]\n  \
                   luna-plugin validate <katalog>\n  \
                   luna-plugin dir\n\n\
                 Katalog: {DEFAULT_CATALOG_URL} (nadpisywany przez LUNA_PLUGIN_CATALOG)"
            );
            if command != "help" && command != "--help" && command != "-h" {
                std::process::exit(2);
            }
        }
    }
    Ok(())
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1).cloned())
}

fn url_or(args: &[String], default: &str) -> String {
    arg_value(args, "--url").unwrap_or_else(|| default.to_owned())
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch == '\t' || ch == '\n' || ch == '\r' {
                ' '
            } else {
                ch
            }
        })
        .collect()
}
