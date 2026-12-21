//! The container side of the bridge, installed in the factory's base image
//! as `/opt/yarvis/bridge`, with `/usr/local/bin/gh` linked to it.
//!
//! - `bridge serve`: the container end of the pipe, run by yarvis-server
//!   through `container exec -i`.
//! - `gh <args>`, or `bridge gh <args>`: the gh shim.
//! - `bridge image-users` and `bridge seal-layer <users file>`: image
//!   build steps, see [`yarvis_bridge::image`].

use std::path::Path;
use std::process::ExitCode;

use yarvis_bridge::container::{self, PORTS};
use yarvis_bridge::image;

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().collect();
    // Image build steps run before any runtime is needed.
    let step = match (args.get(1).map(String::as_str), args.get(2)) {
        (Some("image-users"), None) => Some(image::print_users()),
        (Some("seal-layer"), Some(users)) => Some(image::seal_layer(Path::new(users))),
        _ => None,
    };
    if let Some(step) = step {
        return match step {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("yarvis: the repo's container setup {e}; the layer can't be used");
                ExitCode::FAILURE
            }
        };
    }
    let invoked_as = args
        .first()
        .map(|arg0| arg0.rsplit('/').next().unwrap_or(arg0).to_string())
        .unwrap_or_default();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("yarvis bridge: {e}");
            return ExitCode::FAILURE;
        }
    };
    if invoked_as == "gh" {
        let code = runtime.block_on(yarvis_bridge::gh::run(args.split_off(1), PORTS.session));
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    match args.get(1).map(String::as_str) {
        Some("gh") => {
            let code = runtime.block_on(yarvis_bridge::gh::run(args.split_off(2), PORTS.session));
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Some("serve") => {
            let code = runtime.block_on(async {
                let listeners = match container::bind(PORTS).await {
                    Ok(listeners) => listeners,
                    Err(e) => {
                        eprintln!("yarvis bridge: couldn't listen: {e}");
                        return 1;
                    }
                };
                match container::serve(tokio::io::stdin(), tokio::io::stdout(), listeners).await {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("yarvis bridge: {e}");
                        1
                    }
                }
            });
            // Not a return: tokio's stdin reader sits on a blocking thread
            // the runtime would wait for at shutdown.
            std::process::exit(code)
        }
        _ => {
            eprintln!("usage: bridge serve | bridge gh <args>");
            ExitCode::from(2)
        }
    }
}
