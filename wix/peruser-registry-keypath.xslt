<?xml version="1.0" encoding="UTF-8"?>
<!--
  Transforms heat.exe output for per-user (HKCU) MSI compliance (ICE38):
  - Removes KeyPath="yes" from harvested <File> elements
  - Adds a per-user HKCU <RegistryValue KeyPath="yes" /> to every harvested <Component>
-->
<xsl:stylesheet
  version="1.0"
  xmlns:xsl="http://www.w3.org/1999/XSL/Transform"
  xmlns:wix="http://schemas.microsoft.com/wix/2006/wi"
  exclude-result-prefixes="wix">

  <xsl:output method="xml" indent="yes" encoding="UTF-8" />

  <xsl:template match="@*|node()">
    <xsl:copy>
      <xsl:apply-templates select="@*|node()" />
    </xsl:copy>
  </xsl:template>

  <xsl:template match="wix:Component">
    <xsl:copy>
      <xsl:apply-templates select="@*" />
      <wix:RegistryValue
        Root="HKCU"
        Key="Software\Gestu\NativeInstall\LlamaFiles"
        Name="{@Id}"
        Type="integer"
        Value="1"
        KeyPath="yes" />
      <xsl:apply-templates select="node()" />
    </xsl:copy>
  </xsl:template>

  <xsl:template match="wix:File/@KeyPath" />
</xsl:stylesheet>
