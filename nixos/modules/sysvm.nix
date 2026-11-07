# SPDX-FileCopyrightText: 2024-2026 TII (SSRC) and the Ghaf contributors
# SPDX-License-Identifier: Apache-2.0
{ self, ... }:
{
  config,
  pkgs,
  lib,
  ...
}:
let
  cfg = config.givc.sysvm;
  rulesFile = "givc-agent-acl/rules.cedar";
  rulesFilePath = "/etc/${rulesFile}";
  givc-agent = pkgs."givc-agent" or self.packages.${pkgs.system}."givc-agent";
  ota-update = pkgs."ota-update" or self.packages.${pkgs.system}."ota-update";
  inherit (lib)
    mkIf
    mkOption
    mkEnableOption
    types
    strings
    lists
    optionalString
    optionalAttrs
    optionals
    literalExpression
    ;
  inherit (builtins) toJSON dirOf;
  inherit (import ./definitions.nix { inherit config lib pkgs; })
    transportSubmodule
    proxySubmodule
    tlsSubmodule
    eventSubmodule
    policyClientSubmodule
    agentAclSubmodule
    validateCedarRules
    agentRulesToCedar
    ;
  # GIVC agent JSON configuration for sysvm
  agentConfig = {
    identity = {
      inherit (cfg.network.agent.transport) name;
      type = 8;
      subType = 9;
      parent = "microvm@${cfg.network.agent.transport.name}.service";
    };
    inherit (cfg) network;
    capabilities = cfg.capabilities // {
      notifier = {
        inherit (cfg.notifier) enable;
        socket = dirOf cfg.notifier.socketPath;
      };
    };
    accessControl = {
      inherit (cfg.accessControl) enable;
      rulesFile = rulesFilePath;
    };
  };
  policyText = agentRulesToCedar cfg.accessControl.agentRules;
  cedarPolicyFile = pkgs.writeText "policy.cedar" policyText;
  validatedCedarRules = validateCedarRules cedarPolicyFile;

in
{
  imports = [
    ./notifier.nix
  ];

  options.givc.sysvm = {
    enable = mkEnableOption "givc sysvm agent module, which is responsible for managing a system VM and respective services";
    enableUserTlsAccess = mkEnableOption ''
      user access to TLS keys for the client to run. This will copy the keys to `/run/givc` and makes it accessible to the group
      `users` (default for regular users in NixOS).
    '';
    accessControl = mkOption {
      type = agentAclSubmodule;
      default = { };
      description = "Access control settings for the GIVC agent module.";
    };

    network = {
      agent = {
        transport = mkOption {
          type = transportSubmodule;
          default = { };
          example = literalExpression ''
            transport =
              {
                name = "net-vm";
                addr = "192.168.100.4";
                protocol = "tcp";
                port = "9000";
              };'';
          description = ''
            Transport configuration of the GIVC agent of type `transportSubmodule`.

            > **Caution**
            > This parameter is used to generate and validate the TLS host name.
          '';
        };
      };
      admin = {
        transport = mkOption {
          type = transportSubmodule;
          default = { };
          defaultText = literalExpression ''
            {
              name = "localhost";
              addr = "127.0.0.1";
              protocol = "tcp";
              port = "9000";
            };'';
          example = literalExpression ''
            admin = {
              {
                name = "admin-vm";
                addr = "192.168.100.3";
                protocol = "tcp";
                port = "9001";
              };'';
          description = "Admin server transport configuration. This configuration tells the agent how to reach the admin server.";
        };
      };
      tls = mkOption {
        type = tlsSubmodule;
        default = { };
        defaultText = literalExpression ''
          tls = {
            enable = true;
            caCertPath = "/etc/givc/ca-cert.pem";
            certPath = /etc/givc/cert.pem";
            keyPath = "/etc/givc/key.pem";
          };'';
        example = literalExpression ''
          tls = {
            enable = true;
            caCertPath = "/etc/ssl/certs/ca-certificates.crt";
            certPath = "/etc/ssl/certs/server.crt";
            keyPath = "/etc/ssl/private/server.key";
          };'';
        description = ''
          TLS options for gRPC connections. It is enabled by default to discourage unprotected connections,
          and requires paths to certificates and key being set. To disable it use `tls.enable = false;`.

          > **Caution**
          > It is recommended to use a global TLS flag to avoid inconsistent configurations that will result in connection errors.
        '';
      };
    };

    capabilities = {
      services = mkOption {
        type = types.listOf types.str;
        default = [
          "reboot.target"
          "poweroff.target"
        ];
        description = ''
          List of systemd services for the manager to administrate. Expects a space separated list.
          Should be a unit file of type 'service' or 'target'.
        '';
      };
      wifi.enable = mkEnableOption ''
        Wifi manager to handle wifi related queries with a defined interface. Deprecated in favor of DBUS proxy.
      '';
      hwid = {
        enable = mkEnableOption ''
          Hardware identifier service that fetches the MAC address from a network interface.
          > **Note**
          > This module is can be used to generate a (somewhat) reproducible hardware id. It is
          > currently unused in the Ghaf project for privacy reasons.
        '';
        interface = mkOption {
          type = types.str;
          default = "";
          description = ''
            Hardware identifier to be used with `hwidService`.
          '';
        };
      };

      socketProxy = {
        enable = mkEnableOption "Socket proxy module to provide a VM-to-VM streaming mechanism with socket endpoints.";
        sockets = mkOption {
          type = types.nullOr (types.listOf proxySubmodule);
          default = null;
          example = literalExpression ''
            givc.appvm.capabilities.socketProxy.sockets = [
              {
                # Configure the remote endpoint
                transport = {
                  name = "gui-vm";
                  addr = "192.168.100.5;
                  port = "9013";
                  protocol = "tcp";
                };
                # Socket path
                socket = "/tmp/.dbusproxy_app.sock";
              }
            ];
          '';
          description = ''
            Optional socket proxy module. The socket proxy provides a VM-to-VM streaming mechanism with socket enpoints, and can be used
            to remote DBUS functionality across VMs. Hereby, the side running the dbusproxy (e.g., a network VM running NetworkManager) is
            considered the 'server', and the receiving end (e.g., the GUI VM) is considered the 'client'.

            The socket proxy module must be configured on both ends with explicit transport information, and must run on a dedicated TCP port.
            The detailed socket proxy options are described in the respective `.socketProxy.*` options.

            > **Note**
            > The socket proxy module is a possible transport mechanism for the DBUS proxy module, and must be appropriately configured on both
            > ends if used. In this use case, the `server` option is configured automatically and does not need to be set.
          '';
        };
      };

      eventProxy = {
        enable = mkEnableOption ''
          Event proxy module to provide a VM-to-VM streaming mechanism for input devices like joystick.
        '';
        events = mkOption {
          type = types.nullOr (types.listOf eventSubmodule);
          default = null;
          example = literalExpression ''
            givc.appvm.eventProxy.events = [
              {
                # Configure the remote endpoint
                transport = {
                  name = "gui-vm";
                  addr = "192.168.100.5;
                  port = "9014";
                  protocol = "tcp";
                };
                # producer of input events
                producer.enable = true;
                consumer.enable = false;
                device = "joystick";
              }
            ];
          '';
          description = ''
            The event proxy provides a VM-to-VM streaming mechanism for input devices like joystick
          '';
        };
      };

      enable = mkEnableOption ''
        update API
      '';
      update.localRole = mkOption {
        type = types.enum [
          "disabled"
          "receiver"
        ];
        default = "disabled";
        description = "Local image update role. Enables staging recovery before the agent starts; host trust anchors must be configured separately.";
      };
      update = {
        enable = mkEnableOption ''
          update API
        '';
        signaturePath = mkOption {
          type = types.str;
          default = "";
          description = "Optional detached manifest signature path for image updates.";
        };
        trustedKey = mkOption {
          type = types.str;
          default = "";
          description = "Trusted Ed25519 update key path.";
        };
        ukiTrustedCert = mkOption {
          type = types.str;
          default = "";
          description = "Trusted UKI Authenticode certificate path.";
        };
        target = mkOption {
          type = types.str;
          default = "";
          description = "Trusted update target identifier.";
        };
        acceptedGenerationFile = mkOption {
          type = types.str;
          default = "/persist/common/ota/accepted-generation";
          description = "Trusted rollback state file.";
        };
      };

      ctap.enable = mkEnableOption ''
        CTAP interaction module for security token proxy host
      '';

      policy = mkOption {
        type = policyClientSubmodule;
        default = { };
        description = "Ghaf policy rules mapped to actions.";
      };
    };

    debug = mkEnableOption ''
      enable appvm GIVC agent debug logging. This increases the verbosity of the logs.

      > **Caution**
      > Enabling debug logging may expose sensitive information in the logs, especially if the appvm uses the DBUS submodule.
    '';
  };

  config = mkIf cfg.enable {

    assertions = [
      {
        assertion = cfg.capabilities.update.localRole != "disabled" -> cfg.capabilities.update.enable;
        message = "Local image updates require the update capability.";
      }
      {
        assertion = cfg.accessControl.enable -> cfg.network.tls.enable;
        message = "Access control is only available with TLS enabled.";
      }
      {
        assertion = cfg.capabilities.services != [ ];
        message = "A list of services (or targets) is required for this module to run.";
      }
      {
        assertion =
          !(
            cfg.network.tls.enable
            && (
              cfg.network.tls.caCertPath == "" || cfg.network.tls.certPath == "" || cfg.network.tls.keyPath == ""
            )
          );
        message = ''
          The TLS configuration requires paths' to CA certificate, service certificate, and service key.
          To disable TLS, set 'tls.enable = false;'.
        '';
      }
      {
        assertion =
          !cfg.capabilities.socketProxy.enable
          || lists.allUnique (map (p: (strings.toInt p.transport.port)) cfg.capabilities.socketProxy.sockets);
        message = "SocketProxy: Each socket proxy instance requires a unique port number.";
      }
      {
        assertion =
          !cfg.capabilities.socketProxy.enable
          || lists.allUnique (map (p: p.socket) cfg.capabilities.socketProxy.sockets);
        message = "SocketProxy: Each socket proxy instance requires a unique socket.";
      }
      {
        assertion =
          !cfg.capabilities.eventProxy.enable
          || lists.allUnique (map (p: (strings.toInt p.transport.port)) cfg.capabilities.eventProxy.events);
        message = "EventProxy: Each event proxy instance requires a unique port number.";
      }
    ];

    givc.sysvm.accessControl.agentRules = [
      # For admin-vm
      {
        permittedVms = [ cfg.network.admin.transport.name ];
        permittedModules = [
          "systemd"
          "locale"
        ]
        ++ optionals cfg.capabilities.ctap.enable [
          "ctap"
        ]
        ++ optionals cfg.capabilities.update.enable [
          "update"
        ]
        ++ optionals cfg.capabilities.wifi.enable [
          "wifimanager"
        ]
        ++ optionals cfg.capabilities.hwid.enable [
          "hwid"
        ]
        ++ optionals cfg.capabilities.policy.enable [
          "policyadmin"
        ];
      }
    ]
    ++ optionals cfg.capabilities.socketProxy.enable [
      {
        permittedVms = map (p: p.transport.name) cfg.capabilities.socketProxy.sockets;
        permittedModules = [
          "socketproxy"
        ];
      }
    ]
    ++ optionals cfg.capabilities.eventProxy.enable (
      let
        consumerEvents = builtins.filter (
          e: e.consumer.enable && e.consumer.permittedSource != null
        ) cfg.capabilities.eventProxy.events;
      in
      optionals (consumerEvents != [ ]) [
        {
          permittedVms = map (e: e.consumer.permittedSource) consumerEvents;
          permittedModules = [
            "eventproxy"
          ];
        }
      ]
    );

    systemd.targets.givc-setup = {
      enable = true;
      description = "Ghaf givc target";
      requires = [ "network.target" ];
      after = [ "network.target" ];
      wantedBy = [ "multi-user.target" ];
    };

    systemd.services.givc-user-key-setup = optionalAttrs cfg.enableUserTlsAccess {
      description = "Prepare givc keys and certificates for user access";
      enable = true;
      wantedBy = [ "local-fs.target" ];
      after = [ "local-fs.target" ];
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${pkgs.rsync}/bin/rsync -r --chown=root:users --chmod=g+rx /etc/givc /run";
        Restart = "no";
      };
    };

    # JSON configuration for GIVC sysvm agent
    environment.etc."givc-agent/config.json".text = toJSON agentConfig;

    systemd.services."givc-${cfg.network.agent.transport.name}" = {
      environment = lib.optionalAttrs (cfg.capabilities.update.localRole != "disabled") {
        GHAF_LOCAL_UPDATE_ROLE = cfg.capabilities.update.localRole;
      };
      serviceConfig.ExecStartPre = lib.optional (
        cfg.capabilities.update.localRole != "disabled"
      ) "${ota-update}/bin/ota-update image local recover-received";

      description = "GIVC remote service manager for system VMs";
      enable = true;
      after = [ "givc-setup.target" ];
      partOf = [ "givc-setup.target" ];
      wantedBy = [ "givc-setup.target" ];
      serviceConfig = {
        Type = "exec";
        ExecStartPre = "${pkgs.coreutils}/bin/cat /etc/givc-agent/config.json";
        ExecStart =
          "${givc-agent}/bin/givc-agent --config /etc/givc-agent/config.json"
          + optionalString cfg.debug " --debug";
        Restart = "on-failure";
        TimeoutStopSec = 5;
        RestartSec = 1;
      };
      path = [
        pkgs.dbus
      ]
      ++ lib.optional cfg.capabilities.update.enable ota-update
      ++ lib.optional cfg.capabilities.ctap.enable pkgs.qubes-ctap;
    };
    networking.firewall.allowedTCPPorts =
      let
        agentPort = strings.toInt cfg.network.agent.transport.port;
        proxyPorts = optionals cfg.capabilities.socketProxy.enable (
          map (p: (strings.toInt p.transport.port)) cfg.capabilities.socketProxy.sockets
        );
        eventPorts = optionals cfg.capabilities.eventProxy.enable (
          map (p: (strings.toInt p.transport.port)) cfg.capabilities.eventProxy.events
        );
      in
      [ agentPort ] ++ proxyPorts ++ eventPorts;
    systemd.tmpfiles.rules = [
      "d ${cfg.capabilities.policy.storePath} 0755 1000 100 -"
    ];

    environment.etc."${rulesFile}" = mkIf cfg.accessControl.enable {
      source = validatedCedarRules;
    };
  };
}
