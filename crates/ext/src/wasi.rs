//! The WASI an extension is linked against.
//!
//! It is linked empty (see `HostState::wasi`), and two parts of it, files and
//! sockets, are empty by having no way in: a file is reached through a
//! directory the host opened first, of which there are none, and a socket is
//! refused when it is asked for. Everything past those doors is code no
//! extension can get to, and there was more of it in the program than in all
//! the rest of WASI. So the doors are here and answer as they always did, and
//! what was behind them is left out.

use wasmtime::component::{Component, HasSelf, Linker, Resource, ResourceTable, ResourceType, types::ComponentItem};
use wasmtime_wasi::{
    WasiView as _,
    cli::{WasiCli, WasiCliView as _},
    clocks::{WasiClocks, WasiClocksView as _},
    filesystem::{WasiFilesystem, WasiFilesystemView as _},
    p2::bindings::{
        cli, clocks,
        filesystem::{
            preopens,
            types::{Descriptor, DirectoryEntryStream, ErrorCode as FileError},
        },
        io::error,
        random,
        sockets::{
            instance_network,
            ip_name_lookup::ResolveAddressStream,
            network::{self, ErrorCode as SocketError, IpAddressFamily, Network},
            tcp::TcpSocket,
            udp::{IncomingDatagramStream, OutgoingDatagramStream, UdpSocket},
        },
        sync::io::{poll, streams},
    },
    random::WasiRandom,
    sockets::{WasiSockets, WasiSocketsView as _},
};

use crate::host::HostState;

type Table = HasSelf<ResourceTable>;

/// Links what `component` can use of WASI, and closes the rest.
pub(crate) fn link(linker: &mut Linker<HostState>, component: &Component) -> wasmtime::Result<()> {
    let l = linker;

    error::add_to_linker::<_, Table>(l, |state| state.ctx().table)?;
    poll::add_to_linker::<_, Table>(l, |state| state.ctx().table)?;
    streams::add_to_linker::<_, Table>(l, |state| state.ctx().table)?;

    clocks::wall_clock::add_to_linker::<_, WasiClocks>(l, HostState::clocks)?;
    clocks::monotonic_clock::add_to_linker::<_, WasiClocks>(l, HostState::clocks)?;
    random::random::add_to_linker::<_, WasiRandom>(l, |state| state.wasi.random())?;
    random::insecure::add_to_linker::<_, WasiRandom>(l, |state| state.wasi.random())?;
    random::insecure_seed::add_to_linker::<_, WasiRandom>(l, |state| state.wasi.random())?;

    cli::exit::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::environment::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::stdin::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::stdout::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::stderr::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::terminal_input::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::terminal_output::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::terminal_stdin::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::terminal_stdout::add_to_linker::<_, WasiCli>(l, HostState::cli)?;
    cli::terminal_stderr::add_to_linker::<_, WasiCli>(l, HostState::cli)?;

    // The list of opened directories, which is empty, and the network, which
    // is a thing to be refused with.
    preopens::add_to_linker::<_, WasiFilesystem>(l, HostState::filesystem)?;
    instance_network::add_to_linker::<_, WasiSockets>(l, HostState::sockets)?;
    network::add_to_linker::<_, WasiSockets>(l, &network::LinkOptions::default(), HostState::sockets)?;

    close(l, component)
}

/// Provides the interfaces for files and sockets that `component` imports,
/// with nothing behind them.
fn close(linker: &mut Linker<HostState>, component: &Component) -> wasmtime::Result<()> {
    let engine = component.engine();

    for (name, item) in component.component_type().imports(engine) {
        // The version all of this is of. Another one is not provided at all,
        // and a component that imports it does not start.
        let Some((interface, version)) = name.split_once('@') else { continue };
        if !version.starts_with("0.2.") {
            continue;
        }
        // What the interface has to hand out, and what it answers on being
        // asked for one.
        let (resources, answered): (&[(&str, ResourceType)], &[&str]) = match interface {
            "wasi:filesystem/types" => (
                &[
                    ("descriptor", ResourceType::host::<Descriptor>()),
                    ("directory-entry-stream", ResourceType::host::<DirectoryEntryStream>()),
                ],
                &["filesystem-error-code"],
            ),
            "wasi:sockets/tcp" => (&[("tcp-socket", ResourceType::host::<TcpSocket>())], &[]),
            "wasi:sockets/udp" => (
                &[
                    ("udp-socket", ResourceType::host::<UdpSocket>()),
                    ("incoming-datagram-stream", ResourceType::host::<IncomingDatagramStream>()),
                    ("outgoing-datagram-stream", ResourceType::host::<OutgoingDatagramStream>()),
                ],
                &[],
            ),
            "wasi:sockets/tcp-create-socket" => (&[], &["create-tcp-socket"]),
            "wasi:sockets/udp-create-socket" => (&[], &["create-udp-socket"]),
            "wasi:sockets/ip-name-lookup" => (
                &[("resolve-address-stream", ResourceType::host::<ResolveAddressStream>())],
                &["resolve-addresses"],
            ),
            _ => continue,
        };
        let ComponentItem::ComponentInstance(instance) = item.ty else { continue };
        let mut linked = linker.instance(name)?;

        for (resource, ty) in resources {
            linked.resource(resource, *ty, |_, _| Ok(()))?;
        }
        for function in answered {
            match *function {
                "filesystem-error-code" => linked.func_wrap(
                    function,
                    |_, (_,): (Resource<error::Error>,)| Ok((None::<FileError>,)),
                )?,
                "create-tcp-socket" => linked.func_wrap(function, |_, (_,): (IpAddressFamily,)| {
                    Ok((Err::<Resource<TcpSocket>, _>(SocketError::AccessDenied),))
                })?,
                "create-udp-socket" => linked.func_wrap(function, |_, (_,): (IpAddressFamily,)| {
                    Ok((Err::<Resource<UdpSocket>, _>(SocketError::AccessDenied),))
                })?,
                "resolve-addresses" => {
                    linked.func_wrap(function, |_, (_, _): (Resource<Network>, String)| {
                        Ok((Err::<Resource<ResolveAddressStream>, _>(
                            SocketError::PermanentResolverFailure,
                        ),))
                    })?
                }
                _ => unreachable!("every answer is above"),
            }
        }
        // The rest is done to a file or a socket, and nobody has one.
        for (function, item) in instance.exports(engine) {
            if matches!(item.ty, ComponentItem::ComponentFunc(_)) && !answered.contains(&function) {
                let called = format!("{interface}#{function}");
                linked.func_new(function, move |_, _, _, _| {
                    Err(wasmtime::Error::msg(format!("`{called}` was called without a file or a socket")))
                })?;
            }
        }
    }

    Ok(())
}
