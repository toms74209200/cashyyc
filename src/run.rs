use crate::cli;
use crate::devcontainer;
use crate::devcontainer::WaitFor;
use crate::docker;
use crate::docker::{Docker, DockerCli};
use crate::err;
use crate::error::Result;
use crate::features;
use crate::host_exec::{Host, HostCmd, ProcessHost};
use crate::lifecycle::LifecycleCmd;
use crate::oci;
use crate::registry::{CurlRegistry, Registry};
use crate::setup;
use crate::setup::ContainerTarget;
use crate::tui::{Terminal, TuiTerminal};
use crate::uid::{UidContext, UidUpdate};

fn expand_lifecycle_cmd(
    cmd: &LifecycleCmd,
    cwd: &std::path::Path,
    container_workspace_folder: &str,
    container_env: &std::collections::HashMap<String, String>,
    local_env: &std::collections::HashMap<String, String>,
) -> LifecycleCmd {
    match cmd {
        LifecycleCmd::Shell(s) => LifecycleCmd::Shell(devcontainer::expand_variables(
            s,
            cwd,
            container_workspace_folder,
            container_env,
            local_env,
        )),
        LifecycleCmd::Exec(args) => LifecycleCmd::Exec(
            args.iter()
                .map(|a| {
                    devcontainer::expand_variables(
                        a,
                        cwd,
                        container_workspace_folder,
                        container_env,
                        local_env,
                    )
                })
                .collect(),
        ),
        LifecycleCmd::Parallel(cmds) => LifecycleCmd::Parallel(
            cmds.iter()
                .map(|c| {
                    expand_lifecycle_cmd(
                        c,
                        cwd,
                        container_workspace_folder,
                        container_env,
                        local_env,
                    )
                })
                .collect(),
        ),
    }
}

fn local_env_snapshot() -> std::collections::HashMap<String, String> {
    std::env::vars().collect()
}

pub fn run(args: Vec<String>) -> Result<()> {
    let mut docker = DockerCli;
    let mut reg = CurlRegistry;
    let mut host = ProcessHost;
    let mut term = TuiTerminal;
    match cli::parse_args(&args) {
        cli::Command::Shell { name } => shell(&mut docker, &mut reg, &mut host, name),
        cli::Command::Stop { name } => stop(&mut docker, name),
        cli::Command::Down { name } => down(&mut docker, name),
        cli::Command::Ps { name } => ps(&mut docker, name),
        cli::Command::New => new(&mut reg, &mut term),
        cli::Command::Help => {
            println!(
                "Usage: cyyc <COMMAND>

Commands:
  shell [name]  Open a shell in the dev container
  stop [name]   Stop the dev container (keeps it for reuse)
  down [name]   Remove the dev container
  ps [name]     List dev container configs and their statuses
  help          Print this message
  version       Print version information

Options:
  -h, --help     Print help
  -V, --version  Print version information"
            );
            Ok(())
        }
        cli::Command::Version => {
            println!("cyyc {}", env!("GIT_VERSION"));
            Ok(())
        }
        cli::Command::Unknown(msg) => Err(crate::error::Error::new(msg)),
    }
}

fn new(reg: &mut impl Registry, term: &mut impl Terminal) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let target_path = cwd.join(".devcontainer").join("devcontainer.json");
    if target_path.exists() {
        return Err(err!("{} already exists", target_path.display()));
    }

    let username = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    let tmp_dir = std::env::temp_dir()
        .join(format!("cyyc-{username}"))
        .join("new");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| err!("failed to create temp dir: {e}"))?;

    let token = {
        let output = reg.fetch(
            "https://ghcr.io/token?scope=repository:devcontainers/templates:pull&service=ghcr.io",
        )?;
        if !output.success {
            return Err(err!("failed to fetch OCI token for templates"));
        }
        let json = devcontainer::jsonc::parse(&String::from_utf8_lossy(&output.body))
            .map_err(|e| err!("failed to parse OCI token response: {e}"))?
            .value();
        json.get("token")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| err!("OCI token response missing 'token' field"))?
    };

    let manifest_output = reg.fetch_manifest(
        "https://ghcr.io/v2/devcontainers/templates/manifests/latest",
        &token,
    )?;
    if !manifest_output.success {
        return Err(err!("failed to fetch template collection manifest"));
    }
    let manifest = devcontainer::jsonc::parse(&String::from_utf8_lossy(&manifest_output.body))
        .map_err(|e| err!("failed to parse template collection manifest: {e}"))?
        .value();
    let digest = manifest
        .get("layers")
        .and_then(|l| l.as_array())
        .and_then(|l| l.first())
        .and_then(|l| l.get("digest"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| err!("template collection manifest missing layers[0].digest"))?;

    let collection_output = reg.fetch_blob(
        &format!("https://ghcr.io/v2/devcontainers/templates/blobs/{digest}"),
        &token,
    )?;
    if !collection_output.success {
        return Err(err!("failed to download template collection blob"));
    }

    let collection_json = String::from_utf8(collection_output.body)
        .map_err(|e| err!("template collection is not valid UTF-8: {e}"))?;
    let templates = oci::parse_templates(&collection_json);
    if templates.is_empty() {
        return Err(err!("no templates found in collection"));
    }

    let template_names: Vec<String> = templates.iter().map(|t| t.id.clone()).collect();
    let selected_idx = term
        .select("Template", &template_names)?
        .ok_or_else(|| err!("cancelled"))?;
    let selected_template = &templates[selected_idx];

    let template_token = {
        let scope = format!(
            "repository:devcontainers/templates/{}:pull",
            selected_template.id
        );
        let output = reg.fetch(&format!(
            "https://ghcr.io/token?scope={scope}&service=ghcr.io"
        ))?;
        if !output.success {
            return Err(err!(
                "failed to fetch OCI token for template {}",
                selected_template.id
            ));
        }
        let json = devcontainer::jsonc::parse(&String::from_utf8_lossy(&output.body))
            .map_err(|e| err!("failed to parse OCI token response: {e}"))?
            .value();
        json.get("token")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| err!("OCI token response missing 'token' field"))?
    };

    let manifest_output = reg.fetch_manifest(
        &format!(
            "https://ghcr.io/v2/devcontainers/templates/{}/manifests/latest",
            selected_template.id
        ),
        &template_token,
    )?;
    if !manifest_output.success {
        return Err(err!(
            "failed to fetch manifest for template {}",
            selected_template.id
        ));
    }
    let manifest = devcontainer::jsonc::parse(&String::from_utf8_lossy(&manifest_output.body))
        .map_err(|e| err!("failed to parse template manifest: {e}"))?
        .value();
    let digest = manifest
        .get("layers")
        .and_then(|l| l.as_array())
        .and_then(|l| l.first())
        .and_then(|l| l.get("digest"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| err!("template manifest missing layers[0].digest"))?;

    let template_tar = tmp_dir.join("template.tar");
    let downloaded = reg.download_blob(
        &format!(
            "https://ghcr.io/v2/devcontainers/templates/{}/blobs/{digest}",
            selected_template.id
        ),
        &template_token,
        &template_tar.display().to_string(),
    )?;
    if !downloaded {
        return Err(err!("failed to download template {}", selected_template.id));
    }

    let template_dir = tmp_dir.join("template");
    let _ = std::fs::remove_dir_all(&template_dir);
    std::fs::create_dir_all(&template_dir).map_err(|e| err!("failed to create temp dir: {e}"))?;
    if !reg.unpack_tar(
        &template_tar.display().to_string(),
        &template_dir.display().to_string(),
    )? {
        return Err(err!("failed to extract template"));
    }

    let mut entries = vec![];
    let mut pending = vec![template_dir.clone()];
    while let Some(dir) = pending.pop() {
        let read =
            std::fs::read_dir(&dir).map_err(|e| err!("failed to read {}: {e}", dir.display()))?;
        for path in read.flatten().map(|e| e.path()) {
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(relative) = path.strip_prefix(&template_dir) {
                let content = std::fs::read(&path)
                    .map_err(|e| err!("failed to read {}: {e}", path.display()))?;
                entries.push((relative.display().to_string(), content));
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let template = oci::ExtractedTemplate::parse(entries)?;

    let included = if template.optional_labels.is_empty() {
        vec![]
    } else {
        term.multi_select("Optional files", &template.optional_labels)?
            .ok_or_else(|| err!("cancelled"))?
    };

    let selected = template.select(&included);
    let taken: Vec<&str> = selected
        .paths
        .iter()
        .map(String::as_str)
        .filter(|path| cwd.join(path).exists())
        .collect();
    if !taken.is_empty() {
        return Err(err!("{} already exists", taken.join(", ")));
    }

    let mut option_values = vec![];
    for option in &template.options {
        let (id, value) = match option {
            oci::TemplateOption::Fixed { id, value } => (id.clone(), value.clone()),
            oci::TemplateOption::Choice { id, choices } => {
                let selected = term.select(id, choices)?.ok_or_else(|| err!("cancelled"))?;
                (id.clone(), choices[selected].clone())
            }
        };
        option_values.push(oci::OptionValue { id, value });
    }

    let feature_token = {
        let output = reg.fetch(
            "https://ghcr.io/token?scope=repository:devcontainers/features:pull&service=ghcr.io",
        )?;
        if !output.success {
            return Err(err!("failed to fetch OCI token for features"));
        }
        let json = devcontainer::jsonc::parse(&String::from_utf8_lossy(&output.body))
            .map_err(|e| err!("failed to parse OCI token response: {e}"))?
            .value();
        json.get("token")
            .and_then(|v| v.as_str())
            .map(String::from)
            .ok_or_else(|| err!("OCI token response missing 'token' field"))?
    };

    let manifest_output = reg.fetch_manifest(
        "https://ghcr.io/v2/devcontainers/features/manifests/latest",
        &feature_token,
    )?;
    if !manifest_output.success {
        return Err(err!("failed to fetch feature collection manifest"));
    }
    let manifest = devcontainer::jsonc::parse(&String::from_utf8_lossy(&manifest_output.body))
        .map_err(|e| err!("failed to parse feature collection manifest: {e}"))?
        .value();
    let digest = manifest
        .get("layers")
        .and_then(|l| l.as_array())
        .and_then(|l| l.first())
        .and_then(|l| l.get("digest"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| err!("feature collection manifest missing layers[0].digest"))?;

    let feature_collection_output = reg.fetch_blob(
        &format!("https://ghcr.io/v2/devcontainers/features/blobs/{digest}"),
        &feature_token,
    )?;
    if !feature_collection_output.success {
        return Err(err!("failed to download feature collection blob"));
    }
    let feature_json = String::from_utf8(feature_collection_output.body)
        .map_err(|e| err!("feature collection is not valid UTF-8: {e}"))?;
    let catalog: Vec<String> = oci::parse_features(&feature_json)
        .into_iter()
        .map(|feature| feature.id)
        .collect();
    let feature_ids: Vec<String> = if catalog.is_empty() {
        vec![]
    } else {
        term.multi_select("Features", &catalog)?
            .ok_or_else(|| err!("cancelled"))?
            .iter()
            .map(|&i| catalog[i].clone())
            .collect()
    };

    let files = selected.render(&option_values, &feature_ids)?;

    for file in &files {
        let destination = cwd.join(&file.path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| err!("failed to create {}: {e}", parent.display()))?;
        }
        std::fs::write(&destination, &file.content)
            .map_err(|e| err!("failed to write {}: {e}", destination.display()))?;
        let source = template_dir.join(&file.path);
        let mode = std::fs::metadata(&source)
            .map_err(|e| err!("failed to read {}: {e}", source.display()))?
            .permissions();
        std::fs::set_permissions(&destination, mode)
            .map_err(|e| err!("failed to set mode on {}: {e}", destination.display()))?;
    }

    Ok(())
}

fn shell(
    docker: &mut impl Docker,
    reg: &mut impl Registry,
    host: &mut impl Host,
    name: Option<String>,
) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let local_env = local_env_snapshot();
    let (config_path, config) = open_config(&cwd, name.as_deref())?;
    let config_dir = config_path.parent().unwrap_or(cwd.as_path());

    let target = setup::from_config(&config, &cwd, &config_path, config_dir, &local_env);

    if let Some(value) = config.common().initialize_command.as_ref()
        && let Ok(cmd) = LifecycleCmd::try_from(value)
    {
        let workdir = config.workspace_folder(&cwd, &local_env);
        let cmd = expand_lifecycle_cmd(&cmd, &cwd, &workdir, &Default::default(), &local_env);
        let cmds: Vec<HostCmd> = match &cmd {
            LifecycleCmd::Shell(s) => vec![HostCmd::Shell(s.clone())],
            LifecycleCmd::Exec(args) => vec![HostCmd::Exec(args.clone())],
            LifecycleCmd::Parallel(cmds) => cmds
                .iter()
                .map(|c| match c {
                    LifecycleCmd::Shell(s) => HostCmd::Shell(s.clone()),
                    LifecycleCmd::Exec(args) => HostCmd::Exec(args.clone()),
                    LifecycleCmd::Parallel(_) => unreachable!(),
                })
                .collect(),
        };
        if !host.run_group(&cmds, "initializeCommand")? {
            return Err(err!("initializeCommand failed"));
        }
    }

    let (container_id, restarted) = match lookup_existing(docker, &target, &config_path, &cwd)? {
        Existing::Running { id, .. } => (Some(id), false),
        Existing::Stopped { id, .. } => {
            start_existing(docker, &target, &id)?;
            (Some(id), true)
        }
        Existing::None => (None, false),
    };

    if let Some(id) = container_id {
        let merged = devcontainer::Metadata::for_existing_container(
            docker
                .inspect_format(&id, "{{index .Config.Labels \"devcontainer.metadata\"}}")
                .ok()
                .filter(|o| o.success)
                .map(|o| o.stdout)
                .as_deref(),
            config.common(),
        )
        .merge(config.common());
        let config = config.with_common(merged.config);
        let container_env: std::collections::HashMap<String, String> = docker
            .inspect_format(&id, "{{json .Config.Env}}")
            .ok()
            .filter(|o| o.success)
            .and_then(|o| devcontainer::jsonc::parse(o.stdout.trim()).ok())
            .and_then(|document| {
                document.value().as_array().map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| entry.as_str()?.split_once('='))
                        .map(|(key, value)| (key.to_string(), value.to_string()))
                        .collect()
                })
            })
            .unwrap_or_default();
        let remote_env_args = config.common().remote_env.exec_args(
            &cwd,
            &config.workspace_folder(&cwd, &local_env),
            &container_env,
            &local_env,
        )?;
        let started_at = match restarted {
            true => Some(
                docker
                    .inspect_format(&id, "{{.State.StartedAt}}")
                    .map(|o| o.stdout.trim().to_string())?,
            ),
            false => None,
        };
        for (name, hook, marker, commands) in started_at
            .iter()
            .map(|started_at| {
                (
                    "postStartCommand",
                    WaitFor::PostStartCommand,
                    LifecycleMarker::Once(started_at),
                    &merged.post_start_commands,
                )
            })
            .chain([(
                "postAttachCommand",
                WaitFor::PostAttachCommand,
                LifecycleMarker::Always,
                &merged.post_attach_commands,
            )])
        {
            let workdir = config.workspace_folder(&cwd, &local_env);
            let cmds: Vec<LifecycleCmd> = commands
                .iter()
                .map(|cmd| {
                    expand_lifecycle_cmd(cmd, &cwd, &workdir, &Default::default(), &local_env)
                })
                .collect();
            if cmds.is_empty() {
                continue;
            }
            let remote_user = resolve_lifecycle_user(docker, &config, &id, &cwd);
            if let LifecycleMarker::Once(epoch) = marker
                && !docker.exec_interactive(
                    &remote_user
                        .iter()
                        .flat_map(|user| ["--user".to_string(), user.clone()])
                        .chain([
                            id.clone(),
                            "sh".to_string(),
                            "-c".to_string(),
                            format!(
                                "mkdir -p \"$HOME/.devcontainer\" && \
                                 CONTENT=$(cat \"$HOME/.devcontainer/.{name}Marker\" 2>/dev/null || echo ENOENT) && \
                                 [ \"${{CONTENT:-{epoch}}}\" != '{epoch}' ] && \
                                 echo '{epoch}' > \"$HOME/.devcontainer/.{name}Marker\""
                            ),
                        ])
                        .collect::<Vec<_>>(),
                )?
            {
                continue;
            }
            let wait = config
                .common()
                .wait_for
                .as_ref()
                .is_none_or(|wait_for| wait_for.requires(&hook));
            for cmd in &cmds {
                run_lifecycle_in_container(
                    docker,
                    cmd,
                    &id,
                    &workdir,
                    name,
                    remote_user.as_deref(),
                    &remote_env_args,
                    wait,
                )?;
            }
        }
        return exec_in_container(docker, id, &config, &cwd, &remote_env_args);
    }

    let features_plan: Option<(features::InstallPlan, std::path::PathBuf)> =
        if !config.common().features.is_empty() {
            Some(download_features(
                reg,
                host,
                &config.common().features,
                &config.common().override_feature_install_order,
                config_dir,
                &cwd,
            )?)
        } else {
            None
        };

    let service = match &target {
        ContainerTarget::Compose(c) => Some(
            docker
                .compose_config_json(&c.global_args)
                .ok()
                .filter(|o| o.success)
                .and_then(|o| devcontainer::ComposeResolved::parse(&o.stdout))
                .and_then(|mut cfg| cfg.services.remove(&c.service))
                .ok_or_else(|| err!("failed to resolve compose service `{}`", c.service))?,
        ),
        ContainerTarget::Single(_) => None,
    };
    let (dockerfile, build_args, build_target) = match (&config, &target, service.as_ref()) {
        (devcontainer::DevcontainerConfig::Dockerfile(c), ContainerTarget::Single(s), _) => {
            let build = devcontainer::normalize_dockerfile_config(c);
            (s.dockerfile.clone(), build.args, build.target)
        }
        (devcontainer::DevcontainerConfig::DockerfileBuild(c), ContainerTarget::Single(s), _) => (
            s.dockerfile.clone(),
            c.build.args.clone(),
            c.build.target.clone(),
        ),
        (
            _,
            _,
            Some(devcontainer::ServiceResolved {
                source: devcontainer::ServiceSource::Build { build },
                ..
            }),
        ) => (
            Some(std::path::Path::new(&build.context).join(&build.dockerfile)),
            build.args.clone(),
            build.target.clone(),
        ),
        _ => (None, Default::default(), None),
    };
    let image_label = match match (&config, service.as_ref(), dockerfile) {
        (devcontainer::DevcontainerConfig::Image(c), _, _) => {
            if !docker.pull_streamed(&c.image)? {
                return Err(err!("`docker pull` failed"));
            }
            Some(c.image.clone())
        }
        (
            _,
            Some(devcontainer::ServiceResolved {
                source: devcontainer::ServiceSource::Image { image },
                ..
            }),
            _,
        ) => Some(image.clone()),
        (_, _, Some(path)) => devcontainer::Dockerfile::parse(
            &std::fs::read_to_string(&path)
                .map_err(|e| err!("failed to read Dockerfile {}: {e}", path.display()))?,
        )
        .and_then(|dockerfile| dockerfile.base_image(&build_args, build_target.as_deref())),
        _ => None,
    }
    .filter(|image| image != "scratch")
    {
        None => None,
        Some(image) => match match docker.image_config(&image)? {
            output if output.success => output,
            _ if !docker.pull_streamed(&image)? => {
                return Err(err!("`docker pull` failed for base image `{image}`"));
            }
            _ => docker.image_config(&image)?,
        } {
            output if output.success => {
                docker::ImageConfig::parse(output.stdout.trim()).metadata_label
            }
            output => {
                return Err(err!(
                    "failed to inspect base image `{image}`: {}",
                    output.stderr.trim()
                ));
            }
        },
    };
    let metadata = devcontainer::Metadata::for_container(
        image_label.as_deref(),
        features_plan
            .iter()
            .flat_map(|(plan, _)| plan.features())
            .map(|f| &f.metadata),
        config.common(),
    );
    let merged = metadata.merge(config.common());
    let config = config.with_common(merged.config);
    let target = setup::from_config(&config, &cwd, &config_path, config_dir, &local_env);

    let feature_users = features::FeatureInstallUsers::new(
        config
            .common()
            .container_user
            .as_deref()
            .or(service.as_ref().and_then(|s| s.user.as_deref())),
        config.common().remote_user.as_deref(),
    );
    let build_config = match &config {
        devcontainer::DevcontainerConfig::Dockerfile(c) => {
            Some(devcontainer::normalize_dockerfile_config(c))
        }
        devcontainer::DevcontainerConfig::DockerfileBuild(c) => Some(c.build.clone()),
        devcontainer::DevcontainerConfig::Image(_)
        | devcontainer::DevcontainerConfig::DockerCompose(_) => None,
    };
    let target = if let Some((ref plan, ref fdir)) = features_plan {
        match target {
            ContainerTarget::Single(s) => {
                let base = match &s.dockerfile {
                    None => format!("FROM {}", s.image_tag),
                    Some(p) => {
                        let content = std::fs::read_to_string(p)
                            .map_err(|e| err!("failed to read Dockerfile: {e}"))?;
                        match build_config.as_ref().and_then(|b| b.target.as_deref()) {
                            Some(t) => {
                                format!("{content}\nFROM {t} AS {}", features::FEATURE_TARGET_STAGE)
                            }
                            None => content,
                        }
                    }
                };
                let content = features::feature_dockerfile(&base, plan, &feature_users);
                let dockerfile_path = fdir.join("Dockerfile.features");
                std::fs::write(&dockerfile_path, &content)
                    .map_err(|e| err!("failed to write feature Dockerfile: {e}"))?;
                ContainerTarget::Single(setup::ContainerSetup {
                    image_tag: format!("{}-features", docker::image_tag(&cwd)),
                    dockerfile: Some(dockerfile_path),
                    ..s
                })
            }
            ContainerTarget::Compose(c) => {
                let base = match service.as_ref().map(|s| s.feature_base_source()) {
                    Some(devcontainer::FeatureBaseSource::Image(img)) => {
                        Some(format!("FROM {img}"))
                    }
                    Some(devcontainer::FeatureBaseSource::DockerfilePath(p)) => {
                        std::fs::read_to_string(p).ok()
                    }
                    None => None,
                }
                .ok_or_else(|| err!("failed to resolve compose service base for features"))?;
                let content = features::feature_dockerfile(&base, plan, &feature_users);
                let dockerfile_path = fdir.join("Dockerfile.features");
                std::fs::write(&dockerfile_path, &content)
                    .map_err(|e| err!("failed to write feature Dockerfile: {e}"))?;
                let override_content = format!(
                    "{}    build:\n      dockerfile: {}\n      context: {}\n      additional_contexts:\n        {}: {}\n",
                    c.override_content,
                    dockerfile_path.display(),
                    fdir.display(),
                    features::FEATURE_CONTENT_SOURCE,
                    fdir.display()
                );
                ContainerTarget::Compose(devcontainer::ComposeArgs {
                    override_content,
                    ..c
                })
            }
        }
    } else {
        target
    };

    let id: String = match target {
        ContainerTarget::Single(s) => {
            if let Some((_, ref fdir)) = features_plan {
                let base = build_config.unwrap_or(devcontainer::BuildConfig {
                    dockerfile: None,
                    context: Some(fdir.display().to_string()),
                    target: None,
                    args: Default::default(),
                    cache_from: None,
                    options: vec![],
                });
                let build = devcontainer::BuildConfig {
                    dockerfile: s.dockerfile.as_ref().map(|p| p.display().to_string()),
                    target: base
                        .target
                        .as_ref()
                        .map(|_| features::FEATURE_TARGET_STAGE.to_string()),
                    options: base
                        .options
                        .iter()
                        .cloned()
                        .chain([
                            "--build-context".to_string(),
                            format!("{}={}", features::FEATURE_CONTENT_SOURCE, fdir.display()),
                        ])
                        .collect(),
                    ..base
                };
                let build_args =
                    devcontainer::container_build_args(&build, config_dir, &s.image_tag);
                if !docker.build_streamed(&build_args)? {
                    return Err(err!("`docker build` for features failed"));
                }
            } else if let Some(build) = build_config {
                let build_args =
                    devcontainer::container_build_args(&build, config_dir, &s.image_tag);
                if !docker.build_streamed(&build_args)? {
                    return Err(err!("`docker build` failed"));
                }
            }
            #[cfg(target_os = "linux")]
            let image_tag = {
                use std::os::unix::fs::MetadataExt;
                let image_user = docker
                    .inspect_format(&s.image_tag, "{{.Config.User}}")
                    .ok()
                    .filter(|o| o.success)
                    .map(|o| o.stdout.trim().to_string())
                    .unwrap_or_default();
                let meta = std::fs::metadata("/proc/self")
                    .map_err(|e| err!("Failed to get process metadata: {e}"))?;
                let host_uid = meta.uid();
                let host_gid = meta.gid();
                let update = UidUpdate::resolve(
                    UidContext::Single {
                        base_image: &s.image_tag,
                        image_user: &image_user,
                    },
                    config.common(),
                    &s.run_args,
                    host_uid,
                    host_gid,
                    &cwd,
                )
                .filter(|update| {
                    image_user_ids(docker, &s.image_tag, update.remote_user())
                        != Some((host_uid, host_gid))
                });
                match update {
                    Some(update) => {
                        if let UidUpdate::Single {
                            uid_tag,
                            remote_user,
                            new_uid,
                            new_gid,
                            image_user: img_user,
                        } = &update
                        {
                            run_uid_docker_build(
                                docker,
                                uid_tag,
                                remote_user,
                                *new_uid,
                                *new_gid,
                                img_user,
                                &s.image_tag,
                            )?;
                        }
                        update.uid_tag().to_string()
                    }
                    None => s.image_tag.clone(),
                }
            };
            #[cfg(not(target_os = "linux"))]
            let image_tag = s.image_tag.clone();

            let output = docker.image_config(&image_tag)?;
            if !output.success && s.override_command == Some(false) {
                return Err(err!(
                    "Failed to inspect image (overrideCommand: false): {}",
                    output.stderr.trim()
                ));
            }
            let image_config = docker::ImageConfig::parse(if output.success {
                output.stdout.trim()
            } else {
                ""
            });
            let mut run_args = s.run_args;
            run_args.extend(["--label".to_string(), metadata.label()]);
            run_args.extend(["--entrypoint".to_string(), "/bin/sh".to_string()]);
            run_args.push(image_tag.clone());
            run_args.extend(devcontainer::container_start_args(
                s.override_command,
                &merged.entrypoints,
                &image_config.entrypoint,
                &image_config.cmd,
            ));
            let output = docker.run_container(&run_args)?;
            if !output.success {
                return Err(err!("`docker run` failed: {}", output.stderr.trim()));
            }
            docker::parse_container_id(&output.stdout)
                .ok_or_else(|| err!("Failed to get container ID from `docker run`"))?
        }
        ContainerTarget::Compose(c) => {
            let username = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
            let compose_dir = std::env::temp_dir()
                .join(format!("cyyc-{}", username))
                .join("docker-compose");
            std::fs::create_dir_all(&compose_dir)
                .map_err(|e| err!("Failed to create compose override directory: {e}"))?;
            let existing_id = {
                let output = docker.ps_ids(&[c.filter1.clone(), c.filter2.clone()], true)?;
                if !output.success {
                    return Err(err!(
                        "`docker ps` failed with status {}: {}",
                        output.status,
                        output.stderr.trim()
                    ));
                }
                docker::parse_container_id(&output.stdout)
            };
            let persisted_override = existing_id.as_deref().and_then(|id| {
                let out = docker
                    .inspect_format(
                        id,
                        "{{index .Config.Labels \"com.docker.compose.project.config_files\"}}",
                    )
                    .ok()?;
                let config_files = out.stdout.trim().to_string();
                config_files.split(',').find_map(|f| {
                    let p = std::path::Path::new(f.trim());
                    let is_features_override = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| {
                            n.contains("docker-compose.devcontainer.containerFeatures")
                                || p.starts_with(&compose_dir)
                        })
                        .unwrap_or(false);
                    if is_features_override && p.exists() {
                        Some(p.to_path_buf())
                    } else {
                        None
                    }
                })
            });
            let no_recreate = existing_id.is_some();
            let override_path = if let Some(p) = persisted_override {
                p
            } else {
                let timestamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let p = compose_dir.join(format!("{}-{}.yml", c.project_name, timestamp));
                #[cfg(target_os = "linux")]
                let override_content = if !no_recreate {
                    (|| -> Option<String> {
                        use std::os::unix::fs::MetadataExt;
                        let image = match service.as_ref()?.feature_base_source() {
                            devcontainer::FeatureBaseSource::Image(img) => img,
                            devcontainer::FeatureBaseSource::DockerfilePath(_) => return None,
                        };
                        let image_user = docker
                            .inspect_format(&image, "{{.Config.User}}")
                            .ok()
                            .filter(|o| o.success)
                            .map(|o| o.stdout.trim().to_string())
                            .unwrap_or_default();
                        let meta = std::fs::metadata("/proc/self").ok()?;
                        let host_uid = meta.uid();
                        let host_gid = meta.gid();
                        let update = UidUpdate::resolve(
                            UidContext::Compose {
                                override_content: &c.override_content,
                                service: &c.service,
                                image: &image,
                                image_user: &image_user,
                            },
                            config.common(),
                            &[],
                            host_uid,
                            host_gid,
                            &cwd,
                        )?;
                        if image_user_ids(docker, &image, update.remote_user())
                            == Some((host_uid, host_gid))
                        {
                            return None;
                        }
                        if let UidUpdate::Compose {
                            uid_tag,
                            remote_user,
                            new_uid,
                            new_gid,
                            image_user: img_user,
                            override_content: new_content,
                        } = update
                        {
                            run_uid_docker_build(
                                docker,
                                &uid_tag,
                                &remote_user,
                                new_uid,
                                new_gid,
                                &img_user,
                                &image,
                            )
                            .ok()?;
                            Some(new_content)
                        } else {
                            None
                        }
                    })()
                    .unwrap_or_else(|| c.override_content.clone())
                } else {
                    c.override_content.clone()
                };
                #[cfg(not(target_os = "linux"))]
                let override_content = c.override_content.clone();
                std::fs::write(&p, &override_content)
                    .map_err(|e| err!("Failed to write compose override file: {e}"))?;
                if !no_recreate {
                    let mut build_args = c.global_args.clone();
                    build_args.extend(["-f".to_string(), p.display().to_string()]);
                    build_args.push("build".to_string());
                    build_args.extend(c.services.iter().cloned());
                    if !docker.compose_build_streamed(&build_args)? {
                        return Err(err!("`docker compose build` failed"));
                    }
                    let mut resolved_args = c.global_args.clone();
                    resolved_args.extend(["-f".to_string(), p.display().to_string()]);
                    let resolved = docker
                        .compose_config_json(&resolved_args)
                        .ok()
                        .filter(|o| o.success)
                        .and_then(|o| devcontainer::ComposeResolved::parse(&o.stdout))
                        .and_then(|mut cfg| cfg.services.remove(&c.service));
                    let image_config = docker::ImageConfig::parse(
                        &resolved
                            .as_ref()
                            .and_then(|svc| docker.image_config(svc.image()).ok())
                            .filter(|o| o.success)
                            .map(|o| o.stdout)
                            .unwrap_or_default(),
                    );
                    let override_content = resolved
                        .map(|svc| svc.command)
                        .unwrap_or_default()
                        .to_compose_override(
                            &override_content,
                            &c.service,
                            &metadata.label(),
                            config.common().override_command,
                            &merged.entrypoints,
                            &image_config.entrypoint,
                            &image_config.cmd,
                        );
                    std::fs::write(&p, override_content)
                        .map_err(|e| err!("Failed to write compose override file: {e}"))?;
                }
                p
            };
            let mut up_args = c.global_args.clone();
            up_args.extend(["-f".to_string(), override_path.display().to_string()]);
            up_args.extend(["up".to_string(), "-d".to_string()]);
            if no_recreate {
                up_args.push("--no-recreate".to_string());
            }
            up_args.extend(c.services.iter().cloned());
            if !docker.compose(&up_args)? {
                return Err(err!("`docker compose up` failed"));
            }
            let output = docker.ps_ids(&[c.filter1.clone(), c.filter2.clone()], false)?;
            if !output.success {
                return Err(err!("`docker ps` failed: {}", output.stderr.trim()));
            }
            docker::parse_container_id(&output.stdout)
                .ok_or_else(|| err!("Failed to get container ID from `docker compose up`"))?
        }
    };
    let created_at = docker
        .inspect_format(&id, "{{.Created}}")
        .map(|o| o.stdout.trim().to_string())?;
    let started_at = docker
        .inspect_format(&id, "{{.State.StartedAt}}")
        .map(|o| o.stdout.trim().to_string())?;
    let container_env: std::collections::HashMap<String, String> = docker
        .inspect_format(&id, "{{json .Config.Env}}")
        .ok()
        .filter(|o| o.success)
        .and_then(|o| devcontainer::jsonc::parse(o.stdout.trim()).ok())
        .and_then(|document| {
            document.value().as_array().map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.as_str()?.split_once('='))
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect()
            })
        })
        .unwrap_or_default();
    let remote_env_args = config.common().remote_env.exec_args(
        &cwd,
        &config.workspace_folder(&cwd, &local_env),
        &container_env,
        &local_env,
    )?;
    for (name, hook, marker, commands) in [
        (
            "onCreateCommand",
            WaitFor::OnCreateCommand,
            LifecycleMarker::Once(&created_at),
            &merged.on_create_commands,
        ),
        (
            "updateContentCommand",
            WaitFor::UpdateContentCommand,
            LifecycleMarker::Once(&created_at),
            &merged.update_content_commands,
        ),
        (
            "postCreateCommand",
            WaitFor::PostCreateCommand,
            LifecycleMarker::Once(&created_at),
            &merged.post_create_commands,
        ),
        (
            "postStartCommand",
            WaitFor::PostStartCommand,
            LifecycleMarker::Once(&started_at),
            &merged.post_start_commands,
        ),
        (
            "postAttachCommand",
            WaitFor::PostAttachCommand,
            LifecycleMarker::Always,
            &merged.post_attach_commands,
        ),
    ] {
        let workdir = config.workspace_folder(&cwd, &local_env);
        let cmds: Vec<LifecycleCmd> = commands
            .iter()
            .map(|cmd| expand_lifecycle_cmd(cmd, &cwd, &workdir, &Default::default(), &local_env))
            .collect();
        if cmds.is_empty() {
            continue;
        }
        let remote_user = resolve_lifecycle_user(docker, &config, &id, &cwd);
        if let LifecycleMarker::Once(epoch) = marker
            && !docker.exec_interactive(
                &remote_user
                    .iter()
                    .flat_map(|user| ["--user".to_string(), user.clone()])
                    .chain([
                        id.clone(),
                        "sh".to_string(),
                        "-c".to_string(),
                        format!(
                            "mkdir -p \"$HOME/.devcontainer\" && \
                             CONTENT=$(cat \"$HOME/.devcontainer/.{name}Marker\" 2>/dev/null || echo ENOENT) && \
                             [ \"${{CONTENT:-{epoch}}}\" != '{epoch}' ] && \
                             echo '{epoch}' > \"$HOME/.devcontainer/.{name}Marker\""
                        ),
                    ])
                    .collect::<Vec<_>>(),
            )?
        {
            continue;
        }
        let wait = config
            .common()
            .wait_for
            .as_ref()
            .is_none_or(|wait_for| wait_for.requires(&hook));
        for cmd in &cmds {
            run_lifecycle_in_container(
                docker,
                cmd,
                &id,
                &workdir,
                name,
                remote_user.as_deref(),
                &remote_env_args,
                wait,
            )?;
        }
    }
    exec_in_container(docker, id, &config, &cwd, &remote_env_args)
}

fn stop(docker: &mut impl Docker, name: Option<String>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let local_env = local_env_snapshot();
    let (config_path, config) = open_config(&cwd, name.as_deref())?;
    let config_dir = config_path.parent().unwrap_or(cwd.as_path());
    let target = setup::from_config(&config, &cwd, &config_path, config_dir, &local_env);

    if let Existing::Running { id, .. } = lookup_existing(docker, &target, &config_path, &cwd)? {
        match &target {
            ContainerTarget::Single(_) => {
                if !docker.stop(&id)? {
                    return Err(err!("`docker stop` failed"));
                }
            }
            ContainerTarget::Compose(c) => {
                let mut stop_args = c.global_args.clone();
                stop_args.push("stop".to_string());
                stop_args.extend(c.services.iter().cloned());
                if !docker.compose(&stop_args)? {
                    return Err(err!("`docker compose stop` failed"));
                }
            }
        }
    }
    Ok(())
}

fn ps(docker: &mut impl Docker, _name: Option<String>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let local_env = local_env_snapshot();
    let devcontainer_dir = cwd.join(".devcontainer");
    let configs = discover_configs(&devcontainer_dir);

    if configs.is_empty() {
        return Err(err!(
            "No devcontainer.json found in {}",
            devcontainer_dir.display()
        ));
    }

    let root_config = devcontainer_dir.join("devcontainer.json");

    for config_path in &configs {
        let name = if config_path == &root_config {
            "default".to_string()
        } else {
            config_path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown".to_string())
        };

        let content = std::fs::read_to_string(config_path)
            .map_err(|e| err!("Failed to read {}: {e}", config_path.display()))?;
        let config = devcontainer::parse_config(&content)
            .ok_or_else(|| err!("Failed to parse {}", config_path.display()))?;

        let config_dir = config_path.parent().unwrap_or(cwd.as_path());
        let target = setup::from_config(&config, &cwd, config_path, config_dir, &local_env);

        match lookup_existing(docker, &target, config_path, &cwd)? {
            Existing::Running { id, .. } => {
                let short_id = &id[..id.len().min(12)];
                println!("{name}\trunning\t{short_id}");
            }
            Existing::Stopped { .. } => {
                println!("{name}\tstopped");
            }
            Existing::None => {
                println!("{name}\tnone");
            }
        }
    }

    Ok(())
}

fn down(docker: &mut impl Docker, name: Option<String>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let local_env = local_env_snapshot();
    let (config_path, config) = open_config(&cwd, name.as_deref())?;
    let config_dir = config_path.parent().unwrap_or(cwd.as_path());
    let target = setup::from_config(&config, &cwd, &config_path, config_dir, &local_env);

    match &target {
        ContainerTarget::Single(_) => match lookup_existing(docker, &target, &config_path, &cwd)? {
            Existing::Running { id, .. } | Existing::Stopped { id, .. } => {
                if !docker.remove(&id)? {
                    return Err(err!("`docker rm` failed"));
                }
            }
            Existing::None => {}
        },
        ContainerTarget::Compose(c) => {
            let mut down_args = c.global_args.clone();
            down_args.push("down".to_string());
            if !docker.compose(&down_args)? {
                return Err(err!("`docker compose down` failed"));
            }
        }
    }
    Ok(())
}

fn exec_in_container(
    d: &mut impl Docker,
    id: String,
    config: &devcontainer::DevcontainerConfig,
    cwd: &std::path::Path,
    remote_env_args: &[String],
) -> Result<()> {
    let local_env = local_env_snapshot();
    let container_workspace_folder = config.workspace_folder(cwd, &local_env);
    let container_env: std::collections::HashMap<String, String> = d
        .exec_capture(&[id.as_str(), "printenv"].map(String::from))
        .ok()
        .filter(|o| o.success)
        .map(|o| {
            o.stdout
                .lines()
                .filter_map(|line| {
                    let mut parts = line.splitn(2, '=');
                    Some((
                        parts.next()?.to_string(),
                        parts.next().unwrap_or("").to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let remote_user_from_config = config.common().remote_user.as_deref().map(|u| {
        devcontainer::expand_variables(
            u,
            cwd,
            &container_workspace_folder,
            &container_env,
            &local_env,
        )
    });
    let remote_user = remote_user_from_config.or_else(|| {
        d.inspect_format(&id, "{{.Config.User}}")
            .ok()
            .map(|o| o.stdout.trim().to_string())
            .filter(|user| !user.is_empty())
    });
    let shell = d
        .exec_capture(&[id.as_str(), "printenv", "SHELL"].map(String::from))
        .ok()
        .and_then(|o| {
            let s = o.stdout.trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        })
        .or_else(|| {
            remote_user.as_deref().and_then(|user| {
                d.exec_capture(&[id.as_str(), "getent", "passwd", user].map(String::from))
                    .ok()
                    .and_then(|o| devcontainer::parse_shell_from_passwd(o.stdout.trim()))
            })
        })
        .unwrap_or_else(|| "/bin/sh".to_string());
    let mut exec_args = vec!["-it".to_string()];
    if let Some(user) = remote_user {
        exec_args.extend(["--user".to_string(), user]);
    }
    exec_args.extend(["--workdir".to_string(), container_workspace_folder.clone()]);
    exec_args.extend(remote_env_args.iter().cloned());
    exec_args.extend([id, shell]);
    if !d.exec_interactive(&exec_args)? {
        return Err(err!("`docker exec` failed"));
    }
    Ok(())
}

fn download_features(
    reg: &mut impl Registry,
    host: &mut impl Host,
    features_map: &std::collections::HashMap<String, devcontainer::jsonc::Value>,
    override_order: &[String],
    devcontainer_dir: &std::path::Path,
    cwd: &std::path::Path,
) -> Result<(features::InstallPlan, std::path::PathBuf)> {
    let username = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    let features_dir = std::env::temp_dir()
        .join(format!("cyyc-{username}"))
        .join("features")
        .join(docker::image_tag(cwd));
    std::fs::create_dir_all(&features_dir)
        .map_err(|e| err!("failed to create features temp dir: {e}"))?;

    let mut sorted: Vec<(&String, &devcontainer::jsonc::Value)> = features_map.iter().collect();
    sorted.sort_by_key(|(k, _)| k.as_str());

    let mut resolved = Vec::new();
    for (idx, (id, options)) in sorted.iter().enumerate() {
        let source = {
            let raw = features::FeatureSource::parse(id)?;
            match raw {
                features::FeatureSource::Local(p) if p.is_relative() => {
                    features::FeatureSource::Local(devcontainer_dir.join(&p))
                }
                other => other,
            }
        };
        let feature_dir = features_dir.join(idx.to_string());
        std::fs::create_dir_all(&feature_dir)
            .map_err(|e| err!("failed to create feature dir: {e}"))?;
        match &source {
            features::FeatureSource::Local(path) => {
                if !host.copy_dir(
                    &format!("{}/.", path.display()),
                    &feature_dir.display().to_string(),
                )? {
                    return Err(err!("failed to copy local feature from {}", path.display()));
                }
            }
            features::FeatureSource::Tarball(url) => {
                let tarball = feature_dir.join("feature.tgz");
                if !reg.download(url, &tarball.display().to_string())? {
                    return Err(err!("failed to download feature from {url}"));
                }
                if !reg.unpack_tar(
                    &tarball.display().to_string(),
                    &feature_dir.display().to_string(),
                )? {
                    return Err(err!("failed to extract {}", tarball.display()));
                }
            }
            features::FeatureSource::Oci {
                registry,
                path,
                version,
            } => {
                let tarball = feature_dir.join("feature.tgz");
                let token = {
                    let url = format!(
                        "https://{registry}/token?scope=repository:{path}:pull&service={registry}"
                    );
                    let output = reg.fetch(&url)?;
                    if !output.success {
                        return Err(err!("failed to fetch OCI token for {registry}/{path}"));
                    }
                    let json = devcontainer::jsonc::parse(&String::from_utf8_lossy(&output.body))
                        .map_err(|e| err!("failed to parse OCI token response: {e}"))?
                        .value();
                    json.get("token")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .ok_or_else(|| err!("OCI token response missing 'token' field"))?
                };
                let manifest_url = format!("https://{registry}/v2/{path}/manifests/{version}");
                let output = reg.fetch_manifest(&manifest_url, &token)?;
                if !output.success {
                    return Err(err!(
                        "failed to fetch OCI manifest for {registry}/{path}:{version}"
                    ));
                }
                let manifest = devcontainer::jsonc::parse(&String::from_utf8_lossy(&output.body))
                    .map_err(|e| err!("failed to parse OCI manifest: {e}"))?
                    .value();
                let digest = manifest
                    .get("layers")
                    .and_then(|l| l.as_array())
                    .and_then(|l| l.first())
                    .and_then(|l| l.get("digest"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| err!("OCI manifest missing layers[0].digest"))?;
                let blob_url = format!("https://{registry}/v2/{path}/blobs/{digest}");
                if !reg.download_blob(&blob_url, &token, &tarball.display().to_string())? {
                    return Err(err!("failed to download OCI blob for {registry}/{path}"));
                }
                if !reg.unpack_tar(
                    &tarball.display().to_string(),
                    &feature_dir.display().to_string(),
                )? {
                    return Err(err!("failed to extract {}", tarball.display()));
                }
            }
        }
        let manifest_content =
            std::fs::read_to_string(feature_dir.join("devcontainer-feature.json"))
                .map_err(|e| err!("devcontainer-feature.json not found in feature {id}: {e}"))?;
        let manifest = features::FeatureManifest::parse(id, options, &manifest_content)?;
        resolved.push(features::Feature {
            short_id: manifest.id,
            metadata: manifest.metadata,
            dir: feature_dir,
            options: manifest.options,
            installs_after: manifest.installs_after,
            container_env: manifest.container_env,
        });
    }

    let plan = features::InstallPlan::new(resolved, override_order)?;
    Ok((plan, features_dir))
}

enum Existing {
    Running { id: String },
    Stopped { id: String },
    None,
}

fn open_config(
    cwd: &std::path::Path,
    name: Option<&str>,
) -> Result<(std::path::PathBuf, devcontainer::DevcontainerConfig)> {
    let devcontainer_dir = cwd.join(".devcontainer");
    let configs = discover_configs(&devcontainer_dir);
    let config_path = select_config(&configs, &devcontainer_dir, name)?;
    let content = std::fs::read_to_string(&config_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            err!(
                "Dev container config ({}) not found.",
                config_path.display()
            )
        } else {
            err!("Dev container config ({}): {e}", config_path.display())
        }
    })?;
    let config = devcontainer::parse_config(&content).ok_or_else(|| {
        err!(
            "Failed to parse dev container config ({}).",
            config_path.display()
        )
    })?;
    Ok((config_path, config))
}

fn discover_configs(devcontainer_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut configs = vec![];
    let root = devcontainer_dir.join("devcontainer.json");
    if root.is_file() {
        configs.push(root);
    }
    if let Ok(entries) = std::fs::read_dir(devcontainer_dir) {
        let mut named: Vec<_> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| {
                let p = e.path().join("devcontainer.json");
                p.is_file().then_some(p)
            })
            .collect();
        named.sort();
        configs.extend(named);
    }
    configs
}

fn select_config(
    configs: &[std::path::PathBuf],
    devcontainer_dir: &std::path::Path,
    name: Option<&str>,
) -> Result<std::path::PathBuf> {
    match (configs, name) {
        ([], _) => Err(err!(
            "No devcontainer.json found in {}",
            devcontainer_dir.display()
        )),
        ([c], _) => Ok(c.clone()),
        (cs, Some(n)) => {
            let path = devcontainer_dir.join(n).join("devcontainer.json");
            if cs.iter().any(|c| c == &path) {
                Ok(path)
            } else {
                Err(err!("Dev container config ({}) not found.", path.display()))
            }
        }
        (cs, None) => {
            let names: Vec<_> = cs
                .iter()
                .filter_map(|p| {
                    p.parent()
                        .and_then(|d| d.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                })
                .collect();
            Err(err!(
                "Multiple devcontainer configs found. Specify a name: {}",
                names.join(", ")
            ))
        }
    }
}

fn lookup_existing(
    docker: &mut impl Docker,
    target: &ContainerTarget,
    config_path: &std::path::Path,
    cwd: &std::path::Path,
) -> Result<Existing> {
    match target {
        ContainerTarget::Compose(c) => {
            if let Some(id) = compose_ps(docker, c, false)? {
                return Ok(Existing::Running { id });
            }
            if let Some(id) = compose_ps(docker, c, true)? {
                return Ok(Existing::Stopped { id });
            }
            Ok(Existing::None)
        }
        ContainerTarget::Single(_) => {
            if let Some(c) = single_lookup(docker, false, config_path, cwd)? {
                return Ok(Existing::Running { id: c.id });
            }
            if let Some(c) = single_lookup(docker, true, config_path, cwd)? {
                return Ok(Existing::Stopped { id: c.id });
            }
            Ok(Existing::None)
        }
    }
}

fn compose_ps(
    d: &mut impl Docker,
    c: &devcontainer::ComposeArgs,
    all_states: bool,
) -> Result<Option<String>> {
    let output = d.ps_ids(&[c.filter1.clone(), c.filter2.clone()], all_states)?;
    if !output.success {
        return Err(err!(
            "`docker ps` failed with status {}: {}",
            output.status,
            output.stderr.trim()
        ));
    }
    Ok(docker::parse_container_id(&output.stdout))
}

fn single_lookup(
    d: &mut impl Docker,
    all_states: bool,
    config_path: &std::path::Path,
    cwd: &std::path::Path,
) -> Result<Option<docker::Container>> {
    let output = d.ps_ids(&["label=devcontainer.config_file".to_string()], all_states)?;
    if !output.success {
        return Err(err!(
            "`docker ps` failed with status {}: {}",
            output.status,
            output.stderr.trim()
        ));
    }
    let ids = docker::parse_container_ids(&output.stdout);
    if ids.is_empty() {
        return Ok(None);
    }
    let inspect = d.inspect(&ids)?;
    if !inspect.success {
        return Ok(None);
    }
    Ok(docker::find_container(
        inspect.stdout.trim(),
        config_path,
        cwd,
    ))
}

enum LifecycleMarker<'a> {
    Always,
    Once(&'a str),
}

#[expect(
    clippy::too_many_arguments,
    reason = "docker exec takes each of these as its own option"
)]
fn run_lifecycle_in_container(
    d: &mut impl Docker,
    cmd: &LifecycleCmd,
    container_id: &str,
    workdir: &str,
    name: &str,
    remote_user: Option<&str>,
    env_args: &[String],
    wait: bool,
) -> Result<()> {
    let user_args: Vec<String> = if let Some(user) = remote_user {
        vec!["--user".to_string(), user.to_string()]
    } else {
        vec![]
    };
    let exec_prefix = || {
        let mut a = user_args.clone();
        a.extend(env_args.iter().cloned());
        a.extend([
            "--workdir".to_string(),
            workdir.to_string(),
            container_id.to_string(),
        ]);
        a
    };
    let argvs: Vec<Vec<String>> = match cmd {
        LifecycleCmd::Shell(s) => {
            let mut a = exec_prefix();
            a.extend(["sh".to_string(), "-c".to_string(), s.clone()]);
            vec![a]
        }
        LifecycleCmd::Exec(args) => {
            let mut a = exec_prefix();
            a.extend(args.iter().cloned());
            vec![a]
        }
        LifecycleCmd::Parallel(cmds) => cmds
            .iter()
            .map(|c| {
                let mut a = exec_prefix();
                match c {
                    LifecycleCmd::Shell(s) => {
                        a.extend(["sh".to_string(), "-c".to_string(), s.clone()]);
                    }
                    LifecycleCmd::Exec(args) => {
                        a.extend(args.iter().cloned());
                    }
                    LifecycleCmd::Parallel(_) => {}
                }
                a
            })
            .collect(),
    };
    if wait {
        if !d.exec_group(&argvs, true, name)? {
            return Err(err!("{name} failed"));
        }
    } else {
        d.exec_group(&argvs, false, name)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn image_user_ids(d: &mut impl Docker, image: &str, user: &str) -> Option<(u32, u32)> {
    let username = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    let uid_dir = std::env::temp_dir()
        .join(format!("cyyc-{username}"))
        .join("uid");
    std::fs::create_dir_all(&uid_dir).ok()?;
    let passwd_path = uid_dir.join(format!("passwd-{}", std::process::id()));
    let copied = d
        .copy_from_image(image, "/etc/passwd", &passwd_path.display().to_string())
        .is_ok_and(|o| o.success);
    if !copied {
        return None;
    }
    let passwd = std::fs::read_to_string(&passwd_path).ok();
    let _ = std::fs::remove_file(&passwd_path);
    crate::uid::passwd_uid_gid(&passwd?, user)
}

#[cfg(target_os = "linux")]
fn run_uid_docker_build(
    d: &mut impl Docker,
    uid_tag: &str,
    remote_user: &str,
    new_uid: u32,
    new_gid: u32,
    image_user: &str,
    base_image: &str,
) -> Result<()> {
    let username = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    let uid_dir = std::env::temp_dir()
        .join(format!("cyyc-{username}"))
        .join("uid");
    std::fs::create_dir_all(&uid_dir).map_err(|e| err!("Failed to create uid temp dir: {e}"))?;
    let dockerfile_path = uid_dir.join("updateUID.Dockerfile");
    std::fs::write(&dockerfile_path, crate::uid::UPDATE_UID_DOCKERFILE)
        .map_err(|e| err!("Failed to write updateUID.Dockerfile: {e}"))?;
    let args = [
        "-f",
        &dockerfile_path.display().to_string(),
        "-t",
        uid_tag,
        "--build-arg",
        &format!("BASE_IMAGE={base_image}"),
        "--build-arg",
        &format!("REMOTE_USER={remote_user}"),
        "--build-arg",
        &format!("NEW_UID={new_uid}"),
        "--build-arg",
        &format!("NEW_GID={new_gid}"),
        "--build-arg",
        &format!("IMAGE_USER={image_user}"),
        &uid_dir.display().to_string(),
    ]
    .map(String::from);
    if !d.build_streamed(&args)? {
        return Err(err!("`docker build` for UID update failed"));
    }
    Ok(())
}

fn resolve_lifecycle_user(
    d: &mut impl Docker,
    config: &devcontainer::DevcontainerConfig,
    container_id: &str,
    cwd: &std::path::Path,
) -> Option<String> {
    let local_env = local_env_snapshot();
    let workdir = config.workspace_folder(cwd, &local_env);
    match config.common().remote_user.as_deref() {
        Some(u) => Some(devcontainer::expand_variables(
            u,
            cwd,
            &workdir,
            &Default::default(),
            &local_env,
        )),
        None => d
            .inspect_format(container_id, "{{.Config.User}}")
            .ok()
            .map(|o| o.stdout.trim().to_string())
            .filter(|user| !user.is_empty()),
    }
}

fn start_existing(docker: &mut impl Docker, target: &ContainerTarget, id: &str) -> Result<()> {
    match target {
        ContainerTarget::Single(_) => {
            if !docker.start(id)? {
                return Err(err!("`docker start` failed"));
            }
        }
        ContainerTarget::Compose(c) => {
            let mut start_args = c.global_args.clone();
            start_args.push("start".to_string());
            start_args.extend(c.services.iter().cloned());
            if !docker.compose(&start_args)? {
                return Err(err!("`docker compose start` failed"));
            }
        }
    }
    Ok(())
}
