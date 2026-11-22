import { useEffect, useMemo, useState } from "react";
import { ActionIcon, AppShell, Badge, Button, Group, Image, Modal, Stack, Tabs, Text, Tooltip, useMantineColorScheme } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { IconAdjustments, IconChartBar, IconEye, IconFileSettings, IconMoon, IconRoute, IconSun } from "@tabler/icons-react";

import { COMMANDS, EVENTS, ProfileInfo, invoke, isTauri, listen } from "./backend";
import { BuildPanel } from "./components/BuildPanel";
import { Catalogue, DEFAULTS, LEVELS, Values, expectedStages, levelOf, loadCatalogue } from "./catalog";
import { Advanced } from "./pages/Advanced";
import { ConfigFiles } from "./pages/ConfigFiles";
import { Guided } from "./pages/Guided";
import { Reports } from "./pages/Reports";
import { Output, Target, buildArgs, outputReady, useBuild, useStored } from "./state";

export function App() {
  const [tab, setTab] = useState<string>("guided");
  const [target, setTarget] = useStored<Target>("target", { instance: "", profile: "Default", worlds: [], seasons: [] });
  const [values, setValues] = useStored<Values>("values", { ...DEFAULTS, ...LEVELS.balanced.values });
  const [output, setOutput] = useStored<Output>("output", { dest: "mo2", modName: "LODForge Output", folder: "", enable: false });
  const [info, setInfo] = useState<ProfileInfo | null>(null);
  // What the CLI says a build takes; the command line follows its defaults once it is known.
  const [catalogue, setCatalogue] = useState<Catalogue | null>(null);
  const [step, setStep] = useState(0);
  const [showBuild, setShowBuild] = useState(false);
  const build = useBuild();
  const { colorScheme, toggleColorScheme } = useMantineColorScheme();

  // New options added after a profile was saved get their defaults.
  useEffect(() => setValues((v) => ({ ...DEFAULTS, ...v })), [setValues]);

  // `lodforge-ui --instance <folder> [--profile <name>]` wins over the remembered instance.
  useEffect(() => {
    invoke<{ instance?: string | null; profile?: string | null }>(COMMANDS.launchArgs).then((a) => {
      if (a?.instance) setTarget((t) => ({ ...t, instance: a.instance!, profile: a.profile ?? t.profile }));
    });
  }, [setTarget]);

  // The option table is checked against the CLI in use; an option it would refuse is shown.
  useEffect(() => {
    loadCatalogue().then(({ catalogue, errors }) => {
      setCatalogue(catalogue);
      if (errors.length) notifications.show({ color: "red", title: "This lodforge.exe does not match the UI", message: errors.map((e) => e.message).join("\n"), autoClose: false });
    });
  }, []);

  // A scan belongs to the instance and profile it read: another one needs its own scan before
  // anything is built from it or its config files are shown.
  useEffect(() => setInfo(null), [target.instance, target.profile]);

  // The viewer runs on its own; the backend reports when it ends with an error.
  useEffect(() => {
    const sub = listen(EVENTS.viewerError, (p) => notifications.show({ color: "red", title: "Viewer", message: String(p), autoClose: false }));
    return () => {
      sub.then((f) => f());
    };
  }, []);

  // eslint-disable-next-line react-hooks/exhaustive-deps -- the catalogue changes what buildArgs leaves out
  const command = useMemo(() => buildArgs(target, values, output), [target, values, output, catalogue]);
  // Rough stage count for the progress bar.
  const expected = useMemo(() => expectedStages(values, target.worlds.length, target.seasons.length), [values, target]);

  const startBuild = async () => {
    if (output.enable && (await invoke<boolean>(COMMANDS.mo2Running))) {
      notifications.show({ color: "red", title: "Mod Organizer is open", message: "Close it before enabling the mod, or untick “Enable”." });
      return;
    }
    try {
      await build.start(command);
      setShowBuild(true);
    } catch (e) {
      notifications.show({ color: "red", title: "Build did not start", message: String(e) });
    }
  };

  const level = levelOf(values);
  const canBuild = !!info && target.worlds.length > 0 && outputReady(output) && !build.state.running;
  return (
    <AppShell header={{ height: 64 }} padding="lg">
      <AppShell.Header>
        <Group h="100%" px="lg" justify="space-between" wrap="nowrap">
          <Group gap="sm" wrap="nowrap">
            <Image src="icon.png" w={40} h={40} />
            <div>
              <Text fw={700} size="lg" lh={1.1}>
                LODForge
              </Text>
              <Text size="xs" c="dimmed">
                distant LOD for Skyrim SE
              </Text>
            </div>
          </Group>
          <Tabs value={tab} onChange={(t) => t && setTab(t)} variant="pills">
            <Tabs.List>
              <Tabs.Tab value="guided" leftSection={<IconRoute size={16} />}>
                Guided
              </Tabs.Tab>
              <Tabs.Tab value="advanced" leftSection={<IconAdjustments size={16} />}>
                Advanced
              </Tabs.Tab>
              <Tabs.Tab value="config" leftSection={<IconFileSettings size={16} />}>
                Config files
              </Tabs.Tab>
              <Tabs.Tab value="reports" leftSection={<IconChartBar size={16} />}>
                Reports
              </Tabs.Tab>
            </Tabs.List>
          </Tabs>
          <Group gap="xs" wrap="nowrap">
            {!isTauri && (
              <Badge color="gray" variant="light">
                preview (mock backend)
              </Badge>
            )}
            <Badge variant="light">{level === "custom" ? "Custom" : LEVELS[level].label}</Badge>
            {build.state.startedAt > 0 && (
              <Button size="xs" variant={build.state.running ? "filled" : "light"} leftSection={<IconEye size={14} />} onClick={() => setShowBuild(true)}>
                {build.state.running ? "Building…" : "Last build"}
              </Button>
            )}
            <Tooltip label="Light / dark">
              <ActionIcon variant="default" onClick={toggleColorScheme} aria-label="Toggle colour scheme">
                {colorScheme === "dark" ? <IconSun size={16} /> : <IconMoon size={16} />}
              </ActionIcon>
            </Tooltip>
          </Group>
        </Group>
      </AppShell.Header>
      <AppShell.Main>
        {tab === "guided" && (
          <Guided target={target} setTarget={setTarget} info={info} setInfo={setInfo} values={values} setValues={setValues} output={output} setOutput={setOutput} onBuild={startBuild} building={build.state.running} step={step} setStep={setStep} />
        )}
        {tab === "advanced" && (
          <Stack>
            <Advanced values={values} setValues={setValues} command={command} />
            <Group justify="flex-end">
              <Button color="green" disabled={!canBuild} onClick={startBuild}>
                Start build
              </Button>
            </Group>
          </Stack>
        )}
        {tab === "config" && <ConfigFiles ready={!!info} instance={target.instance} />}
        {tab === "reports" && <Reports worlds={info?.worlds ?? target.worlds} output={output} instance={target.instance} />}
      </AppShell.Main>
      <Modal opened={showBuild} onClose={() => setShowBuild(false)} size="xl" title="Build" centered>
        <BuildPanel state={build.state} expected={expected} onCancel={build.cancel} />
        {!build.state.running && build.state.exitCode !== null && (
          <Group justify="flex-end" mt="md">
            <Button variant="default" onClick={() => (setShowBuild(false), setTab("reports"))}>
              Tree report
            </Button>
            <Button
              onClick={() =>
                invoke(COMMANDS.openViewer, { req: { instance: target.instance, profile: target.profile, world: target.worlds[0] ?? "Tamriel", out: output.dest === "folder" ? output.folder : null, mo2_mod: output.dest === "mo2" ? output.modName : null } }).catch((e) =>
                  notifications.show({ color: "red", title: "Viewer", message: String(e) }),
                )
              }
            >
              Inspect LODs
            </Button>
          </Group>
        )}
      </Modal>
    </AppShell>
  );
}
