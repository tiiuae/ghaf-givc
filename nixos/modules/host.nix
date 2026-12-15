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
  cfg = config.givc.host;
  rulesFile = "givc-agent-acl/rules.cedar";
  rulesFilePath = "/etc/${rulesFile}";
  givc-agent = pkgs."givc-agent" or self.packages.${pkgs.system}."givc-agent";
  ota-update = pkgs."ota-update" or self.packages.${pkgs.system}."ota-update";
  inherit (lib)
    mkOption
    mkEnableOption
    mkIf
    optionals
    types
    literalExpression
    optionalString
    ;
  inherit (builtins) toJSON;
  inherit (import ./definitions.nix { inherit config lib pkgs; })
    transportSubmodule
    tlsSubmodule
    policyClientSubmodule
    agentAclSubmodule
    agentRulesToCedar
    validateCedarRules
    ;
  # GIVC agent JSON configuration for host
  agentConfig = {
    identity = {
      inherit (cfg.network.agent.transport) name;
      type = 0;
      subType = 1;
    };
    inherit (cfg) network capabilities;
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
  options.givc.host = {
    enable = mkEnableOption "givc host agent module, which is responsible for managing system VMs and app VMs.";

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
                name = "host";
                addr = "192.168.100.2";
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
            transport =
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
          "sleep.target"
          "suspend.target"
        ];
        example = literalExpression ''
          services = [
            "poweroff.target"
            "reboot.target"
          ];'';
        description = ''
          List of systemd units for the manager to administrate. Expects a space separated list.
          Should be a unit file of type 'service' or 'target'.
        '';
      };
      vmServices = {
        adminVm = mkOption {
          type = types.str;
          default = "";
          example = literalExpression ''
            adminVm = "microvm@admin-vm.service";
          '';
          description = ''
            List of admin VM services for the host to administrate, which is joined with the generic "services" option.
            Expects a space separated list. Should be a unit file of type 'service'.
          '';
        };

        systemVms = mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = literalExpression ''
            systemVms = [
              "microvm@net-vm.service"
              "microvm@gui-vm.service"
            ];'';
          description = ''
            List of system VM services for the host to administrate, which is joined with the generic "services" option.
            Expects a space separated list. Should be a unit file of type 'service'.
          '';
        };

        appVms = mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = literalExpression ''
            appVms = [
              "microvm@app1-vm.service"
              "microvm@app2-vm.service"
            ];'';
          description = ''
            List of app VM services for the host to administrate. Expects a space separated list.
            Should be a unit file of type 'service' or 'target'.
          '';
        };
      };

      enable = mkEnableOption ''
        update module for OTA-related actions on the host via the GIVC agent.
      '';
      update.localRole = mkOption {
        type = types.enum [
          "disabled"
          "host"
        ];
        default = "disabled";
        description = "Local image update role. Enables staging recovery before the agent starts; host trust anchors must be configured separately.";
      };
      update = {
        enable = mkEnableOption ''
          update module for OTA-related actions on the host via the GIVC agent.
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

      policy = mkOption {
        type = policyClientSubmodule;
        default = { };
        description = "Ghaf policy rules mapped to actions.";
      };

    };

    closureUpdates = mkOption {
      type = types.bool;
      default = true;
      description = ''
        Whether this host performs closure-based OTA updates
        (`ota-update cachix` / `local`), which shell out to `nix build` and so
        require the Nix binary on the target.

        Set false on image-based (dm-verity A/B) systems, where updates replace
        whole root images and the store is read-only: `ota-update image` needs
        no Nix, and leaving it enabled ships a package manager -- with store
        write capability -- on an appliance that cannot use it.
      '';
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
    ];

    # JSON configuration for GIVC host agent
    environment.etc."givc-agent/config.json".text = toJSON agentConfig;
    givc.host.accessControl.agentRules = [
      {
        permittedVms = [ cfg.network.admin.transport.name ];
        permittedModules = [
          "systemd"
          "locale"
        ]
        ++ optionals cfg.capabilities.policy.enable [
          "policyadmin"
        ]
        ++ optionals cfg.capabilities.update.enable [
          "update"
        ];
      }
    ];

    systemd.services."givc-${cfg.network.agent.transport.name}" = {
      environment = lib.optionalAttrs (cfg.capabilities.update.localRole != "disabled") {
        GHAF_LOCAL_UPDATE_ROLE = cfg.capabilities.update.localRole;
      };
      serviceConfig.ExecStartPre = lib.optional (
        cfg.capabilities.update.localRole != "disabled"
      ) "${ota-update}/bin/ota-update image local recover-host";

      description = "GIVC remote service manager for the host.";
      enable = true;
      after = [
        "givc-key-setup.service"
        "network.target"
      ];
      wants = [
        "givc-key-setup.service"
        "network.target"
      ];
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        Type = "exec";
        ExecStart =
          "${givc-agent}/bin/givc-agent --config /etc/givc-agent/config.json"
          + optionalString cfg.debug " --debug";
        Restart = "on-failure";
        TimeoutStopSec = 5;
        RestartSec = 1;
      };
      path = [
        config.system.path
        ota-update
        pkgs.openssh
      ]
      # Only the closure-update path invokes `nix build`; the image path shells
      # out to lvs/bootctl/zstd only.
      ++ lib.optional cfg.closureUpdates pkgs.nix;
    };
    networking.firewall.allowedTCPPorts =
      let
        port = lib.strings.toInt cfg.network.agent.transport.port;
      in
      [ port ];
    environment.systemPackages = [
      ota-update
    ];
    systemd.tmpfiles.rules = [
      "d ${cfg.capabilities.policy.storePath} 0755 1000 100 -"
    ];

    environment.etc."${rulesFile}" = mkIf cfg.accessControl.enable {
      source = validatedCedarRules;
    };
  };
}
