// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "image_domain.h"
#include <cstdio>
#include <cstdlib>
#include <limits>
#include <initializer_list>
namespace {
void require(bool condition, const char* message = "image domain contract") {
  if (!condition) { std::fprintf(stderr, "%s\n", message); std::abort(); }
}
}
int main() {
  using namespace MondrianOpenFx;
  const OfxPointD unit{1,1};
  OfxRectI pixels{9,9,9,9}; size_t count = 99;
  require(pixelRegionOfDefinition({2,0.25,5.5,1.75},2,unit,pixels,count));
  require(sameRegion(pixels,{1,0,3,2}) && count == 4);
  require(pixelRegionOfDefinition({-2,-1,8,3},2,unit,pixels,count));
  require(sameRegion(pixels,{-1,-1,4,3}) && count == 20);
  require(pixelRegionOfDefinition({1.25,0,1.25,2},2,unit,pixels,count));
  require(count == 0 && sameRegion(pixels,{0,0,0,0}));
  require(pixelRegionOfDefinition({0,0,4096,2160},1,unit,pixels,count));
  require(sameRegion(pixels,{0,0,4096,2160}) && count == 4096u * 2160);
  require(pixelRegionOfDefinition({0,0,kMaximumRasterAxis,kMaximumRasterAxis},1,unit,pixels,count));
  require(count == size_t(kMaximumRasterAxis) * kMaximumRasterAxis);
  const auto original = pixels; const auto originalCount = count;
  for (const auto& invalid : {OfxRectD{0,0,kMaximumRasterAxis + 1,1},
       OfxRectD{0,0,1,kMaximumRasterAxis + 1},
       OfxRectD{3,0,2,1}, OfxRectD{0,3,2,1}, OfxRectD{0,0,1e100,1},
       OfxRectD{-1e100,0,1,1}, OfxRectD{0,0,std::numeric_limits<double>::infinity(),1},
       OfxRectD{std::numeric_limits<double>::quiet_NaN(),0,2,1}}) {
    require(!pixelRegionOfDefinition(invalid,1,unit,pixels,count));
    require(sameRegion(pixels,original) && count == originalCount);
  }
  require(!pixelRegionOfDefinition({0,0,1,1},0,unit,pixels,count));
  OfxRectD canonical{};
  require(canonicalRegionOfDefinition({-3,-2,5,4},2,{.5,.25},canonical));
  require(canonical.x1 == -12 && canonical.y1 == -8 && canonical.x2 == 20 && canonical.y2 == 16);
  require(pixelRegionOfDefinition(canonical,2,{.5,.25},pixels,count));
  require(sameRegion(pixels,{-3,-2,5,4}) && count == 48);
  require(pixelRegionOfDefinition({-4,-1,10,5},2,{.75,.5},pixels,count));
  require(sameRegion(pixels,{-2,-1,4,3}) && count == 24);
  // Admission is based on actual backing pixels, independent of canonical size.
  require(pixelRegionOfDefinition({0,0,2 * kMaximumRasterAxis,2 * kMaximumRasterAxis},1,{.5,.5},pixels,count));
  require(sameRegion(pixels, original) && count == originalCount);
  for (const auto scale : {OfxPointD{0,1}, OfxPointD{1,-1},
       OfxPointD{std::numeric_limits<double>::infinity(),1},
       OfxPointD{1,std::numeric_limits<double>::quiet_NaN()}}) {
    const auto before = pixels; const auto beforeCount = count;
    const auto beforeCanonical = canonical;
    require(!pixelRegionOfDefinition({0,0,1,1},1,scale,pixels,count));
    require(sameRegion(pixels,before) && count == beforeCount);
    require(!canonicalRegionOfDefinition({0,0,1,1},1,scale,canonical));
    require(canonical.x1 == beforeCanonical.x1 && canonical.y2 == beforeCanonical.y2);
  }
  require(!canonicalRegionOfDefinition({0,0,2,2},std::numeric_limits<double>::max(),unit,canonical));
  const OfxRectI emptyPixels[] = {{7,-5,7,-3}, {-2,4,3,4}, {-4,-3,-4,-3}};
  const OfxRectD emptyCanonical[] = {{28,-20,28,-12}, {-8,16,12,16}, {-16,-12,-16,-12}};
  for (size_t index=0; index<3; ++index) {
    require(canonicalRegionOfDefinition(emptyPixels[index],2,{.5,.25},canonical),
            "empty Source support is valid canonical metadata");
    const auto& wanted = emptyCanonical[index];
    require(canonical.x1 == wanted.x1 && canonical.y1 == wanted.y1 &&
            canonical.x2 == wanted.x2 && canonical.y2 == wanted.y2);
    require(pixelRegionOfDefinition(canonical,2,{.5,.25},pixels,count) &&
            sameRegion(pixels,{0,0,0,0}) && count == 0,
            "empty support must never become a pixel allocation");
  }
  const auto beforeEmptyFailure = canonical;
  require(!canonicalRegionOfDefinition({7,-5,6,-3},1,unit,canonical));
  require(!canonicalRegionOfDefinition({0,0,1,1},std::numeric_limits<double>::denorm_min(),
          {std::numeric_limits<double>::max(),1},canonical),
          "empty-domain support must not admit aliased nonempty pixel edges");
  require(canonical.x1 == beforeEmptyFailure.x1 && canonical.y2 == beforeEmptyFailure.y2);
  const double edge = std::nextafter(1.0 / 3.0, 1.0);
  require(pixelRegionOfDefinition({-edge,-edge,edge,edge},2,{6,3},pixels,count) &&
          sameRegion(pixels,{-2,-2,2,2}) && count == 16,
          "off-grid binary64 edges must enclose the second pixel on both axes");
  size_t neighborCases = 0;
  for (const auto par : {1.0, 1.5, 1.7, 2.0}) {
    for (const auto scale : {OfxPointD{.75,.3}, OfxPointD{3,.5}, OfxPointD{.1,7.0/9.0}}) {
      const OfxRectI grid{-3,-2,5,4};
      require(canonicalRegionOfDefinition(grid,par,scale,canonical) &&
              pixelRegionOfDefinition(canonical,par,scale,pixels,count) &&
              sameRegion(pixels,grid) && count == 48,
              "native integer grid must round-trip without a floating-point halo");
      for (const int origin : {std::numeric_limits<int>::min()+1, -1000, -3, -1, 0, 1, 3, 1000,
                               std::numeric_limits<int>::max()-1}) {
        OfxRectD cell{};
        require(canonicalRegionOfDefinition({origin,origin,origin+1,origin+1},par,scale,cell));
        const OfxRectD regions[] = {
            {std::nextafter(cell.x1,-std::numeric_limits<double>::infinity()),cell.y1,cell.x1,cell.y2},
            {cell.x1,cell.y1,std::nextafter(cell.x1,std::numeric_limits<double>::infinity()),cell.y2},
            {cell.x1,std::nextafter(cell.y1,-std::numeric_limits<double>::infinity()),cell.x2,cell.y1},
            {cell.x1,cell.y1,cell.x2,std::nextafter(cell.y1,std::numeric_limits<double>::infinity())}};
        const OfxRectI wanted[] = {{origin-1,origin,origin,origin+1}, {origin,origin,origin+1,origin+1},
                                   {origin,origin-1,origin+1,origin}, {origin,origin,origin+1,origin+1}};
        for (size_t index=0; index<4; ++index) {
          require(pixelRegionOfDefinition(regions[index],par,scale,pixels,count) &&
                  sameRegion(pixels,wanted[index]) && count == 1,
                  "adjacent canonical encoding must remain on its side of the native integer boundary");
          ++neighborCases;
        }
      }
    }
  }
  const double maximum = std::numeric_limits<double>::max();
  require(canonicalRegionOfDefinition({-3,-2,5,4},maximum,{maximum,maximum},canonical) &&
          pixelRegionOfDefinition(canonical,maximum,{maximum,maximum},pixels,count) &&
          sameRegion(pixels,{-3,-2,5,4}) && count == 48,
          "a finite result must not be lost to an overflowing intermediate multiply");
  std::printf("image domain neighbor corpus: %zu cases passed\n", neighborCases);
  std::puts("image domain conversion: all cases passed");
}
