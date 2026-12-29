//! Select the storage directory before constructing any world-bound panels.
use super::*;
use crate::startup::{
    self, PreparedApp,
    worlds::{SavedWorld, Worlds},
};
use crate::world_setup::OpenSaved;
use anyhow::Result;
use gpui::{Render, div};
use std::path::PathBuf;

pub(super) enum Launch {
    Automatic,
    Create(Entity<WorldSetupModal>),
    Open,
}

pub struct Desktop {
    config: Arc<AppConfig>,
    runtime: Arc<tokio::runtime::Runtime>,
    startup: StartupTimeline,
    worlds: Rc<Worlds>,
    controls: WindowControlFocusHandles,
    welcome: Option<Entity<WorldSetupModal>>,
    workspace: Option<Entity<AppView>>,
    opening: Option<gpui::Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Desktop {
    pub fn open(
        config: Arc<AppConfig>,
        runtime: Arc<tokio::runtime::Runtime>,
        startup: StartupTimeline,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        let data = u_forge_core::UserPaths::discover()?.data_dir;
        Self::for_profile(config, runtime, startup, &data, window, cx)
    }

    fn for_profile(
        config: Arc<AppConfig>,
        runtime: Arc<tokio::runtime::Runtime>,
        startup: StartupTimeline,
        data: &std::path::Path,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        let worlds = Rc::new(Worlds::load(data, &config.storage.db_path)?);
        let saved = worlds.list()?;
        UiTheme::set_sizes(cx, config.ui.interface_size, config.ui.font_size);
        let paths = startup::import_paths(&config.data.schema_dir, &config.data.import_file);
        let form = cx.new(|cx| {
            let mut form = WorldSetupModal::new(
                &paths.schema_dir.to_string_lossy(),
                &paths.import_file.to_string_lossy(),
                cx,
            );
            form.picker(startup.clone(), worlds.clone(), saved, cx);
            form
        });
        let desktop = cx.new(|cx: &mut Context<Self>| {
            let open = cx.subscribe(&form, |this, form, request: &OpenSaved, cx| {
                this.reopen(request.0.clone(), form, cx);
            });
            let create = cx.subscribe(&form, |this, form, request: &WorldCreateRequested, cx| {
                if let Some(app) = this.begin(form, cx) {
                    app.update(cx, |app, cx| app.do_create_world(request.clone(), cx));
                }
            });
            let handoff = cx.subscribe(&form, |this, form, request: &WorldHandoffRequested, cx| {
                if let Some(app) = this.begin(form.clone(), cx) {
                    app.update(cx, |app, cx| {
                        app.create_world(WorldCreation::Handoff(request.0.clone()), form, cx)
                    });
                }
            });
            let close = cx.subscribe(&form, |this, form, _: &WorldSetupClosed, cx| {
                // Dismissing first-run setup still opens a blank workspace.
                if this.welcome.is_some()
                    && let Some(app) = this.begin(form.clone(), cx)
                {
                    form.update(cx, |form, cx| form.remember(cx));
                    app.update(cx, |app, cx| {
                        app.world_setup = None;
                        app._world_setup_subs.clear();
                        cx.notify();
                    });
                }
            });
            Self {
                config,
                runtime,
                startup,
                worlds,
                controls: WindowControlFocusHandles {
                    minimize: cx.focus_handle(),
                    maximize: cx.focus_handle(),
                    close: cx.focus_handle(),
                },
                welcome: Some(form),
                workspace: None,
                opening: None,
                _subscriptions: vec![open, create, handoff, close],
            }
        });
        let weak = desktop.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.upgrade()
                .and_then(|desktop| desktop.read(cx).workspace.clone())
                .is_none_or(|workspace| {
                    workspace.update(cx, |view, cx| view.should_close_window(window, cx))
                })
        });
        Ok(desktop)
    }

    fn install(
        &mut self,
        prepared: PreparedApp,
        path: PathBuf,
        launch: Launch,
        cx: &mut Context<Self>,
    ) -> Entity<AppView> {
        let view = cx.new(|cx| {
            AppView::workspace(
                prepared.snapshot,
                prepared.graph,
                self.config.data.import_file.clone(),
                self.config.data.schema_dir.clone(),
                self.config.clone(),
                self.runtime.clone(),
                self.startup.clone(),
                None,
                path,
                launch,
                cx,
            )
        });
        self.workspace = Some(view.clone());
        self.welcome = None;
        cx.notify();
        view
    }

    fn begin(
        &mut self,
        form: Entity<WorldSetupModal>,
        cx: &mut Context<Self>,
    ) -> Option<Entity<AppView>> {
        // After the first submission the workspace owns retries on the same form.
        self.welcome.as_ref()?;
        let result = self.worlds.allocate().and_then(|path| {
            let mut config = (*self.config).clone();
            config.storage.db_path = path.clone();
            startup::prepare_app(&config, &self.startup).map(|prepared| (prepared, path))
        });
        match result {
            Ok((prepared, path)) => Some(self.install(prepared, path, Launch::Create(form), cx)),
            Err(error) => {
                form.update(cx, |form, cx| {
                    form.set_busy(false, format!("Could not start a world: {error:#}"), cx)
                });
                None
            }
        }
    }

    fn reopen(&mut self, world: SavedWorld, form: Entity<WorldSetupModal>, cx: &mut Context<Self>) {
        let startup = self.startup.clone();
        self.opening = Some(cx.spawn(async move |this, cx| {
            let path = world.path;
            let result = cx
                .background_executor()
                .spawn(async move {
                    startup::reopen_world(&path, &startup).map(|prepared| (prepared, path))
                })
                .await;
            this.update(cx, |desktop, cx| match result {
                Ok((prepared, path)) => {
                    desktop.install(prepared, path, Launch::Open, cx);
                }
                Err(error) => form.update(cx, |form, cx| {
                    tracing::warn!(error = ?error, "Could not open saved world");
                    form.set_busy(false, format!("Could not open {}. Check that its folder and knowledge.db are available. {}", world.name, error.root_cause()), cx)
                }),
            })
            .ok();
        }));
    }
}

#[cfg(test)]
mod tests;

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(app) = &self.workspace {
            return app.clone().into_any_element();
        }
        let body = div()
            .size_full()
            .bg(UiTheme::get(cx).colors.app_surface)
            .child(self.welcome.clone().unwrap());
        crate::window_chrome::frame(
            body,
            self.config.ui.window_controls_left,
            self.controls.clone(),
            window,
        )
    }
}
