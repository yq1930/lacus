# App Server 进程组合

由 `serve` 以产品配置（`--product-home`）真实装配生成，只含进程层，不含 Agent 实例。重新生成：`cargo run -p xtask -- graph`。

```mermaid
%% Generated from live rutis diagnostics; do not edit.
flowchart LR
  subgraph process["process"]
    p1["root"]
    p2["rutis-loader"]
    p76["Attachments"]
    p75["goal"]
    p74["Questions"]
    p73["PromptSuggestion"]
    p72["PrepareModelHost"]
    p71["ContextCompaction"]
    p70["CommandRules"]
    p69["PromptSources"]
    p68["ShellInput"]
    p67["Recall"]
    p66["Wait"]
    p65["WorkspaceTools"]
    p64["BranchTool"]
    p63["ToolExecution"]
    p62["Permission"]
    p61["ModelProvider"]
    p60["Loop"]
    p59["Prompt"]
    p58["ContextPreparation"]
    p57["ToolRegistry"]
    p56["InputQueue"]
    p55["SessionMethods"]
    p54["TimelineTree"]
    p53["SessionBroadcast"]
    p52["session-title"]
    p51["PartRegistry"]
    p50["Transport"]
    p49["Rpc"]
    p48["Connection"]
    p47["UiHost"]
    p46["Collaboration"]
    p45["Agents"]
    p44["CollaborationDirectory"]
    p43["AgentDirectory"]
    p42["PluginManager"]
    p41["memory"]
    p40["Environments"]
    p39["CollaborationModelPolicy"]
    p38["HooksSettings"]
    p37["PermissionRules"]
    p36["SkillsCatalog"]
    p35["ExecutionBackend"]
    p34["Scratch"]
    p33["GitWorkspace"]
    p32["widgets"]
    p31["Terminals"]
    p30["ExecShellSettings"]
    p29["HostPlatform"]
    p28["PromptSuggestionSettings"]
    p27["ExecutionSettings"]
    p26["lsp"]
    p25["Mcp"]
    p24["McpPublication"]
    p23["AuxiliaryModelSettings"]
    p22["ModelLog"]
    p21["notifications"]
    p20["computer"]
    p19["browser"]
    p18["web"]
    p17["SettingsMethods"]
    p16["Settings"]
    p15["Modality"]
    p14["Provider"]
    p13["GrokOAuth"]
    p12["OpenAICodexOAuth"]
    p11["ManagedProviderMethods"]
    p10["PluginFiles"]
    p9["ManagedProviders"]
    p8["ManagementMethods"]
    p7["SessionStore"]
    p6["SqliteStorage"]
    p5["Aimux"]
    p4["FileStorage"]
    p3["ServerControl"]
  end
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p76
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p75
  p16 -->|"lacus_app_server::settings::SettingsService"| p75
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p74
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p73
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p72
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p71
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p70
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p69
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p68
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p67
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p66
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p65
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p64
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p63
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p62
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p61
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p60
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p59
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p58
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p57
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p56
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p55
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p54
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p53
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p52
  p16 -->|"lacus_app_server::settings::SettingsService"| p52
  p48 -->|"lacus_app_server::connection::ConnectionHub"| p50
  p3 -->|"lacus_app_server::control::ServerControl"| p50
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p50
  p45 -->|"lacus_app_server::agents::AgentIndex"| p49
  p46 -->|"lacus_app_server::collaboration::Collaboration"| p49
  p48 -->|"lacus_app_server::connection::ConnectionHub"| p49
  p3 -->|"lacus_app_server::control::ServerControl"| p49
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p49
  p2 -->|"rutis_loader::loader::Loader"| p49
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p48
  p3 -->|"lacus_app_server::control::ServerControl"| p48
  p47 -->|"lacus_app_server::ui_host::UiHost"| p48
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p46
  p45 -->|"lacus_app_server::agents::AgentIndex"| p46
  p44 -->|"lacus_app_server::collaboration::CollaborationDirectory"| p46
  p16 -->|"lacus_app_server::settings::SettingsService"| p46
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p45
  p43 -->|"lacus_app_server::agents::AgentDirectory"| p45
  p16 -->|"lacus_app_server::settings::SettingsService"| p45
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p45
  p7 -->|"lacus_app_server::storage::timeline::SessionStore"| p45
  p2 -->|"rutis_loader::loader::Loader"| p45
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p42
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p42
  p2 -->|"rutis_loader::loader::Loader"| p42
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p41
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p41
  p16 -->|"lacus_app_server::settings::SettingsService"| p41
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p40
  p16 -->|"lacus_app_server::settings::SettingsService"| p40
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p39
  p16 -->|"lacus_app_server::settings::SettingsService"| p39
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p38
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p38
  p16 -->|"lacus_app_server::settings::SettingsService"| p38
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p37
  p16 -->|"lacus_app_server::settings::SettingsService"| p37
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p36
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p36
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p36
  p16 -->|"lacus_app_server::settings::SettingsService"| p36
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p35
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p35
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p34
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p33
  p16 -->|"lacus_app_server::settings::SettingsService"| p33
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p32
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p31
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p31
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p31
  p29 -->|"lacus_agent_capabilities::host_platform::HostPlatform"| p30
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p30
  p27 -->|"lacus_agent_capabilities::execution_settings::ExecutionSettingsHost"| p29
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p29
  p16 -->|"lacus_app_server::settings::SettingsService"| p28
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p27
  p16 -->|"lacus_app_server::settings::SettingsService"| p27
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p26
  p16 -->|"lacus_app_server::settings::SettingsService"| p26
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p25
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p25
  p24 -->|"lacus_app_server::mcp::publication::Publication"| p25
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p25
  p16 -->|"lacus_app_server::settings::SettingsService"| p25
  p1 -->|"lacus_agent_capabilities::host::CredentialVariablesHost"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p24
  p16 -->|"lacus_app_server::settings::SettingsService"| p23
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p22
  p16 -->|"lacus_app_server::settings::SettingsService"| p22
  p43 -->|"dyn rutis_bridge::session::services::HostDispatch#sessions"| p21
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p21
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p21
  p16 -->|"lacus_app_server::settings::SettingsService"| p21
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p20
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p20
  p16 -->|"lacus_app_server::settings::SettingsService"| p20
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p19
  p51 -->|"lacus_agent_runtime::parts::PartRegistry"| p18
  p16 -->|"lacus_app_server::settings::SettingsService"| p18
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p17
  p16 -->|"lacus_app_server::settings::SettingsService"| p17
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p16
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p16
  p14 -->|"lacus_agent_capabilities::host::ModelSelectionHost"| p15
  p14 -->|"lacus_agent_capabilities::host::SelectableModelsHost"| p15
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p15
  p16 -->|"lacus_app_server::settings::SettingsService"| p15
  p5 -->|"lacus_agent_capabilities::host::ModelHost"| p14
  p45 -->|"lacus_app_server::agents::AgentIndex"| p14
  p12 -->|"lacus_app_server::codex_oauth::OpenAICodexOAuthService"| p14
  p13 -->|"lacus_app_server::grok_oauth::GrokOAuthService"| p14
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p14
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p14
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p14
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p13
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p13
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p12
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p12
  p9 -->|"lacus_app_server::managed_provider::ManagedProviders"| p11
  p8 -->|"lacus_app_server::methods::ManagementMethods"| p11
  p4 -->|"lacus_agent_capabilities::file_storage::FileStorage"| p10
  p6 -->|"lacus_app_server::storage::sqlite::SqliteStorage"| p7
```
